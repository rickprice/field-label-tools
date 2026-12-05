//! Reed-Solomon error correction over GF(2^8), for the timecode's
//! metadata packets (see [`crate::ltc`]).
//!
//! The classic byte-oriented code: field polynomial x^8+x^4+x^3+x^2+1
//! (0x11d), generator alpha = 2, first consecutive root alpha^0,
//! systematic (the message bytes are sent unchanged, followed by
//! `nsym` parity bytes). Codewords up to 255 bytes; shorter ones are
//! simply shortened codes. Decoding corrects any mix of `e` unknown byte
//! errors and `f` known-position erasures with `2e + f <= nsym` --
//! erasures (frames the decoder knows it lost) cost half as much as
//! errors. Polynomials are stored highest degree first.
//!
//! Follows the well-known errors-and-erasures construction (Berlekamp-
//! Massey on Forney syndromes, Chien search, Forney's algorithm), as
//! laid out in Wikiversity's "Reed-Solomon codes for coders". The
//! encoder is mirrored in web/index.html's worklet (rsEncode) -- keep
//! the two in sync.

const PRIM: u16 = 0x11d;

struct Tables {
    exp: [u8; 512],
    log: [u8; 256],
}

const TABLES: Tables = build_tables();

const fn build_tables() -> Tables {
    let mut exp = [0u8; 512];
    let mut log = [0u8; 256];
    let mut x: u16 = 1;
    let mut i = 0;
    while i < 255 {
        exp[i] = x as u8;
        log[x as usize] = i as u8;
        x <<= 1;
        if x & 0x100 != 0 {
            x ^= PRIM;
        }
        i += 1;
    }
    while i < 512 {
        exp[i] = exp[i - 255];
        i += 1;
    }
    Tables { exp, log }
}

fn mul(a: u8, b: u8) -> u8 {
    if a == 0 || b == 0 {
        return 0;
    }
    TABLES.exp[TABLES.log[a as usize] as usize + TABLES.log[b as usize] as usize]
}

fn div(a: u8, b: u8) -> u8 {
    debug_assert!(b != 0);
    if a == 0 {
        return 0;
    }
    TABLES.exp[(TABLES.log[a as usize] as usize + 255 - TABLES.log[b as usize] as usize) % 255]
}

/// alpha^power for any (possibly negative) power.
fn alpha_pow(power: i64) -> u8 {
    TABLES.exp[power.rem_euclid(255) as usize]
}

fn inverse(x: u8) -> u8 {
    TABLES.exp[255 - TABLES.log[x as usize] as usize]
}

fn poly_scale(p: &[u8], x: u8) -> Vec<u8> {
    p.iter().map(|&c| mul(c, x)).collect()
}

fn poly_add(p: &[u8], q: &[u8]) -> Vec<u8> {
    let len = p.len().max(q.len());
    let mut r = vec![0u8; len];
    for (i, &c) in p.iter().enumerate() {
        r[i + len - p.len()] = c;
    }
    for (i, &c) in q.iter().enumerate() {
        r[i + len - q.len()] ^= c;
    }
    r
}

fn poly_mul(p: &[u8], q: &[u8]) -> Vec<u8> {
    let mut r = vec![0u8; p.len() + q.len() - 1];
    for (j, &qj) in q.iter().enumerate() {
        for (i, &pi) in p.iter().enumerate() {
            r[i + j] ^= mul(pi, qj);
        }
    }
    r
}

fn poly_eval(p: &[u8], x: u8) -> u8 {
    let mut y = p[0];
    for &c in &p[1..] {
        y = mul(y, x) ^ c;
    }
    y
}

/// Synthetic division by a monic `divisor`: (quotient, remainder).
fn poly_div(dividend: &[u8], divisor: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let mut out = dividend.to_vec();
    let steps = dividend.len() - (divisor.len() - 1);
    for i in 0..steps {
        let coef = out[i];
        if coef != 0 {
            for j in 1..divisor.len() {
                if divisor[j] != 0 {
                    out[i + j] ^= mul(divisor[j], coef);
                }
            }
        }
    }
    let rem = out.split_off(steps);
    (out, rem)
}

fn generator_poly(nsym: usize) -> Vec<u8> {
    let mut g = vec![1u8];
    for i in 0..nsym {
        g = poly_mul(&g, &[1, alpha_pow(i as i64)]);
    }
    g
}

/// The `nsym` parity bytes for `message` (to be sent right after it).
/// `message.len() + nsym` must be at most 255.
pub fn encode(message: &[u8], nsym: usize) -> Vec<u8> {
    assert!(
        message.len() + nsym <= 255,
        "codeword longer than 255 bytes"
    );
    let generator = generator_poly(nsym);
    let mut padded = message.to_vec();
    padded.resize(message.len() + nsym, 0);
    poly_div(&padded, &generator).1
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Uncorrectable;

fn syndromes(codeword: &[u8], nsym: usize) -> Vec<u8> {
    // Leading 0 so indices line up with the reference construction.
    std::iter::once(0)
        .chain((0..nsym).map(|i| poly_eval(codeword, alpha_pow(i as i64))))
        .collect()
}

fn forney_syndromes(synd: &[u8], erasures: &[usize], n: usize) -> Vec<u8> {
    let mut fsynd = synd[1..].to_vec();
    for &pos in erasures {
        let x = alpha_pow((n - 1 - pos) as i64);
        for j in 0..fsynd.len() - 1 {
            fsynd[j] = mul(fsynd[j], x) ^ fsynd[j + 1];
        }
    }
    fsynd
}

fn error_locator(fsynd: &[u8], nsym: usize, erase_count: usize) -> Result<Vec<u8>, Uncorrectable> {
    let mut err_loc = vec![1u8];
    let mut old_loc = vec![1u8];
    let shift = fsynd.len().saturating_sub(nsym);
    for i in 0..nsym - erase_count {
        let k = i + shift;
        let mut delta = fsynd[k];
        for j in 1..err_loc.len() {
            delta ^= mul(err_loc[err_loc.len() - 1 - j], fsynd[k - j]);
        }
        old_loc.push(0);
        if delta != 0 {
            if old_loc.len() > err_loc.len() {
                let new_loc = poly_scale(&old_loc, delta);
                old_loc = poly_scale(&err_loc, inverse(delta));
                err_loc = new_loc;
            }
            err_loc = poly_add(&err_loc, &poly_scale(&old_loc, delta));
        }
    }
    while err_loc.len() > 1 && err_loc[0] == 0 {
        err_loc.remove(0);
    }
    let errs = err_loc.len() - 1;
    if errs * 2 + erase_count > nsym {
        return Err(Uncorrectable);
    }
    Ok(err_loc)
}

/// Chien search: positions (indices into the codeword) of the errors.
fn find_errors(err_loc_reversed: &[u8], n: usize) -> Result<Vec<usize>, Uncorrectable> {
    let errs = err_loc_reversed.len() - 1;
    let positions: Vec<usize> = (0..n)
        .filter(|&i| poly_eval(err_loc_reversed, alpha_pow(i as i64)) == 0)
        .map(|i| n - 1 - i)
        .collect();
    if positions.len() != errs {
        return Err(Uncorrectable);
    }
    Ok(positions)
}

fn correct_errata(
    codeword: &mut [u8],
    synd: &[u8],
    positions: &[usize],
) -> Result<(), Uncorrectable> {
    let n = codeword.len();
    let coef_pos: Vec<usize> = positions.iter().map(|&p| n - 1 - p).collect();
    let mut errata_loc = vec![1u8];
    for &c in &coef_pos {
        errata_loc = poly_mul(&errata_loc, &poly_add(&[1], &[alpha_pow(c as i64), 0]));
    }
    // Error evaluator: (S(x) * Lambda(x)) mod x^(deg Lambda + 1).
    let synd_rev: Vec<u8> = synd.iter().rev().copied().collect();
    let product = poly_mul(&synd_rev, &errata_loc);
    let mut modulus = vec![1u8];
    modulus.resize(errata_loc.len() + 1, 0);
    let (_, remainder) = poly_div(&product, &modulus);
    let err_eval: Vec<u8> = remainder.iter().rev().copied().collect();

    let xs: Vec<u8> = coef_pos
        .iter()
        .map(|&c| alpha_pow(-(255 - c as i64)))
        .collect();
    for (i, &xi) in xs.iter().enumerate() {
        let xi_inv = inverse(xi);
        let mut denominator = 1u8;
        for (j, &xj) in xs.iter().enumerate() {
            if j != i {
                denominator = mul(denominator, 1 ^ mul(xi_inv, xj));
            }
        }
        if denominator == 0 {
            return Err(Uncorrectable);
        }
        let err_eval_rev: Vec<u8> = err_eval.iter().rev().copied().collect();
        let y = mul(xi, poly_eval(&err_eval_rev, xi_inv));
        codeword[positions[i]] ^= div(y, denominator);
    }
    Ok(())
}

/// Corrects `codeword` (message followed by `nsym` parity bytes) in
/// place. `erasures` are indices of bytes known to be missing (their
/// current values are ignored). Returns the number of bytes changed, or
/// `Uncorrectable` if there were too many errors -- in which case the
/// codeword is left as garbage and must not be used.
pub fn decode(
    codeword: &mut [u8],
    nsym: usize,
    erasures: &[usize],
) -> Result<usize, Uncorrectable> {
    if codeword.len() > 255 || nsym == 0 || nsym >= codeword.len() || erasures.len() > nsym {
        return Err(Uncorrectable);
    }
    let original = codeword.to_vec();
    for &pos in erasures {
        codeword[pos] = 0;
    }
    let synd = syndromes(codeword, nsym);
    if synd.iter().all(|&s| s == 0) {
        return Ok(count_changes(&original, codeword));
    }
    let fsynd = forney_syndromes(&synd, erasures, codeword.len());
    let err_loc = error_locator(&fsynd, nsym, erasures.len())?;
    let err_loc_reversed: Vec<u8> = err_loc.iter().rev().copied().collect();
    let mut positions = erasures.to_vec();
    positions.extend(find_errors(&err_loc_reversed, codeword.len())?);
    correct_errata(codeword, &synd, &positions)?;
    if syndromes(codeword, nsym).iter().any(|&s| s != 0) {
        return Err(Uncorrectable);
    }
    Ok(count_changes(&original, codeword))
}

fn count_changes(a: &[u8], b: &[u8]) -> usize {
    a.iter().zip(b).filter(|(x, y)| x != y).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Small deterministic PRNG so the tests are repeatable.
    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            self.0 >> 33
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }

    fn codeword(len: usize, nsym: usize, rng: &mut Lcg) -> Vec<u8> {
        let message: Vec<u8> = (0..len - nsym).map(|_| rng.next() as u8).collect();
        let mut cw = message.clone();
        cw.extend(encode(&message, nsym));
        cw
    }

    fn distinct_positions(count: usize, n: usize, rng: &mut Lcg) -> Vec<usize> {
        let mut out = Vec::new();
        while out.len() < count {
            let p = rng.below(n);
            if !out.contains(&p) {
                out.push(p);
            }
        }
        out
    }

    #[test]
    fn known_vector_matches_the_reference_construction() {
        // "hello world" with 10 parity symbols, from the Wikiversity
        // article's worked example.
        let parity = encode(b"hello world", 10);
        assert_eq!(
            parity,
            [0xed, 0x25, 0x54, 0xc4, 0xfd, 0xfd, 0x89, 0xf3, 0xa8, 0xaa]
        );
    }

    #[test]
    fn a_clean_codeword_has_zero_syndromes() {
        let mut rng = Lcg(1);
        let cw = codeword(200, 32, &mut rng);
        assert!(syndromes(&cw, 32).iter().all(|&s| s == 0));
    }

    #[test]
    fn corrects_every_mix_of_errors_and_erasures_up_to_capacity() {
        let mut rng = Lcg(42);
        for &(len, nsym) in &[(40usize, 8usize), (120, 16), (200, 32), (255, 32)] {
            for errors in 0..=nsym / 2 {
                let max_erasures = nsym - 2 * errors;
                for erasures in [0, max_erasures / 2, max_erasures] {
                    for _ in 0..4 {
                        let clean = codeword(len, nsym, &mut rng);
                        let mut damaged = clean.clone();
                        let positions = distinct_positions(errors + erasures, len, &mut rng);
                        for &p in &positions {
                            damaged[p] ^= (rng.below(255) + 1) as u8;
                        }
                        let erased = &positions[errors..];
                        let result = decode(&mut damaged, nsym, erased);
                        assert!(
                            result.is_ok(),
                            "len {len} nsym {nsym} e {errors} f {erasures}"
                        );
                        assert_eq!(damaged, clean);
                    }
                }
            }
        }
    }

    #[test]
    fn refuses_too_many_errors_rather_than_returning_garbage_unflagged() {
        let mut rng = Lcg(7);
        let mut refused = 0;
        for _ in 0..50 {
            let clean = codeword(100, 16, &mut rng);
            let mut damaged = clean.clone();
            for p in distinct_positions(12, 100, &mut rng) {
                damaged[p] ^= (rng.below(255) + 1) as u8;
            }
            match decode(&mut damaged, 16, &[]) {
                Err(Uncorrectable) => refused += 1,
                // Rare miscorrection to another valid codeword: callers
                // keep a CRC on top for exactly this reason.
                Ok(_) => assert_ne!(damaged, clean),
            }
        }
        assert!(refused > 40, "only {refused} of 50 refused");
    }
}
