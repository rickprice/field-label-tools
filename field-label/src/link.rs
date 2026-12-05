//! Links that open label-qr-gui's web page (`web/index.html`) with the
//! built-in fields already filled in, so another program (a scheduling
//! app's shoot page, say) can send someone straight to a ready slate and
//! timecode without writing any JavaScript of its own.
//!
//! The fields go in an ordinary query string
//! (`index.html?client=Acme%20Co&project=P1&id=7`), so an app can open
//! it from a plain link or button. The page also accepts the same
//! parameters after a `#` instead, for a copy opened from a local file
//! where a query string can get dropped. Values are percent-encoded
//! UTF-8. Only the built-in fields are supported; extra fields (where
//! personal details live) are deliberately left out, which also keeps
//! them out of server logs and browser history.

/// The built-in fields a link can prefill. Any left `None` keep whatever
/// the page would otherwise show.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Prefill {
    pub client: Option<String>,
    pub project: Option<String>,
    pub location: Option<String>,
    pub id: Option<u64>,
    pub name: Option<String>,
}

impl Prefill {
    /// `page_url` (e.g. `https://example.org/slate/index.html`) with this
    /// prefill as its query string, replacing any existing query string
    /// or fragment.
    pub fn url(&self, page_url: &str) -> String {
        let base = page_url.split(['?', '#']).next().unwrap_or(page_url);
        let query = self.query();
        if query.is_empty() {
            base.to_string()
        } else {
            format!("{base}?{query}")
        }
    }

    /// Just the query string, without the leading `?`.
    pub fn query(&self) -> String {
        let id = self.id.map(|id| id.to_string());
        [
            ("client", self.client.as_deref()),
            ("project", self.project.as_deref()),
            ("location", self.location.as_deref()),
            ("id", id.as_deref()),
            ("name", self.name.as_deref()),
        ]
        .into_iter()
        .filter_map(|(key, value)| value.map(|v| format!("{key}={}", percent_encode(v))))
        .collect::<Vec<_>>()
        .join("&")
    }
}

/// Encodes everything except RFC 3986 unreserved characters, which is
/// what the page's `decodeURIComponent` reverses.
fn percent_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_a_query_link_with_only_the_given_fields() {
        let prefill = Prefill {
            client: Some("Acme & Co".into()),
            location: Some("Café Nord".into()),
            id: Some(7),
            ..Default::default()
        };
        assert_eq!(
            prefill.url("https://example.org/slate/index.html?old=1#x"),
            "https://example.org/slate/index.html?client=Acme%20%26%20Co&location=Caf%C3%A9%20Nord&id=7"
        );
    }

    #[test]
    fn an_empty_prefill_is_just_the_page() {
        assert_eq!(Prefill::default().url("index.html"), "index.html");
    }
}
