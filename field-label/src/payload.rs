use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// The JSON payload label-qr-gui (and web/index.html) encode into the QR
/// code. Field order here is the order on the wire, the same order the
/// two front ends write.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct LabelPayload {
    /// Defaults to empty for QR payloads captured before this field
    /// existed.
    #[serde(default)]
    pub client: String,
    pub project: String,
    pub location: String,
    pub id: u64,
    pub name: String,
    /// RFC 3339, UTC, second precision.
    pub timestamp_utc: String,
    /// Project-specific fields from the selected Metadata Set. Open-ended:
    /// keys are whatever the capture-time config defined. Absent from the
    /// JSON entirely when empty.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, String>,
}

impl LabelPayload {
    /// The full payload as compact JSON, as shown in the QR code.
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// The built-in fields only, as compact JSON -- what the timecode's
    /// user bits carry. `extra` is always left out: that is where
    /// personal details (people's names, addresses, phone numbers) live,
    /// and the built-ins are all a reader needs to file a recording.
    pub fn timecode_json(&self) -> String {
        Self {
            extra: BTreeMap::new(),
            ..self.clone()
        }
        .to_json()
    }

    /// Parses either form (full or timecode) back into a payload.
    pub fn from_json(json: &str) -> serde_json::Result<Self> {
        serde_json::from_str(json)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> LabelPayload {
        LabelPayload {
            client: "Acme Co".into(),
            project: "P1".into(),
            location: "North Ridge".into(),
            id: 3,
            name: "overview".into(),
            timestamp_utc: "2026-11-26T00:10:00Z".into(),
            extra: BTreeMap::from([("People".to_string(), "J. Price".to_string())]),
        }
    }

    #[test]
    fn json_key_order_matches_the_front_ends() {
        assert_eq!(
            sample().to_json(),
            r#"{"client":"Acme Co","project":"P1","location":"North Ridge","id":3,"name":"overview","timestamp_utc":"2026-11-26T00:10:00Z","extra":{"People":"J. Price"}}"#
        );
    }

    #[test]
    fn timecode_json_never_carries_extra_fields() {
        let json = sample().timecode_json();
        assert!(!json.contains("extra"));
        assert!(!json.contains("J. Price"));
        let back = LabelPayload::from_json(&json).unwrap();
        assert!(back.extra.is_empty());
        assert_eq!(back.name, "overview");
    }
}
