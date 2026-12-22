//! Original JavaScript signing bytes and the distinct native canonical encoding.
use base64::{engine::general_purpose::STANDARD, Engine};
use ed25519_dalek::{Signature, VerifyingKey};
#[cfg(test)]
use serde_json::json;
use serde_json::Value;
use sha2::{Digest, Sha256};

/// RFC 8410 Ed25519 SubjectPublicKeyInfo DER prefix (OID 1.3.101.112).
pub(crate) const ED25519_SPKI_PREFIX: [u8; 12] = [
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
];

/// Append lowercase hexadecimal bytes directly into `out` using a static lookup table.
pub(crate) fn hex_into(bytes: &[u8], out: &mut String) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.reserve(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
}

/// Lowercase hexadecimal encoder using a static lookup table.
pub(crate) fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    hex_into(bytes, &mut out);
    out
}

/// SHA-256 hexadecimal digest.
pub fn digest(bytes: impl AsRef<[u8]>) -> String {
    hex_encode(&Sha256::digest(bytes.as_ref()))
}

fn push_js_number(n: &serde_json::Number, out: &mut String) {
    let x = n.as_f64().expect("JSON number");
    if x == 0.0 {
        out.push('0');
        return;
    }
    let negative = x < 0.0;
    let raw = x.abs().to_string();
    let (mantissa, exponent) = raw
        .split_once(['e', 'E'])
        .map_or((raw.as_str(), 0), |(m, e)| {
            (m, e.parse::<i32>().expect("exponent"))
        });
    let decimal = mantissa.find('.').unwrap_or(mantissa.len()) as i32 + exponent;
    let mut digits = mantissa.replace('.', "");
    let leading = digits.bytes().take_while(|b| *b == b'0').count();
    digits.drain(..leading);
    let point = decimal - leading as i32;
    while digits.ends_with('0') && digits.len() > 1 {
        digits.pop();
    }
    if negative {
        out.push('-');
    }
    if point > 21 || point <= -6 {
        let exp = point - 1;
        out.push_str(&digits[..1]);
        if digits.len() > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        out.push('e');
        if exp >= 0 {
            out.push('+');
        }
        out.push_str(&exp.to_string());
    } else if point <= 0 {
        out.push_str("0.");
        for _ in 0..(-point) {
            out.push('0');
        }
        out.push_str(&digits);
    } else if point as usize >= digits.len() {
        out.push_str(&digits);
        for _ in 0..(point as usize - digits.len()) {
            out.push('0');
        }
    } else {
        out.push_str(&digits[..point as usize]);
        out.push('.');
        out.push_str(&digits[point as usize..]);
    }
}

fn push_json_str(s: &str, out: &mut String) {
    out.push_str(&serde_json::to_string(s).expect("JSON string"));
}

fn write_legacy_json(value: &Value, out: &mut String) {
    match value {
        Value::Number(n) => push_js_number(n, out),
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_legacy_json(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut entries: Vec<_> = map.iter().collect();
            entries.sort_by_cached_key(|(k, _)| {
                match k
                    .parse::<u32>()
                    .ok()
                    .filter(|n| *n != u32::MAX && n.to_string() == **k)
                {
                    Some(idx) => (0u8, idx),
                    None => (1u8, 0u32),
                }
            });
            out.push('{');
            for (i, (k, v)) in entries.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                push_json_str(k, out);
                out.push(':');
                write_legacy_json(v, out);
            }
            out.push('}');
        }
        _ => out.push_str(&serde_json::to_string(value).expect("JSON")),
    }
}

/// Reproduce JSON.stringify property order and number spelling, not sorted JSON.
pub fn legacy_json(value: &Value) -> String {
    let mut out = String::with_capacity(64);
    write_legacy_json(value, &mut out);
    out
}

/// Remove only the signature; retain original insertion ordering.
pub fn legacy_unsigned(record: &Value) -> Result<String, String> {
    let mut unsigned = record
        .as_object()
        .ok_or("receipt must be an object")?
        .clone();
    unsigned.shift_remove("signature");
    Ok(legacy_json(&Value::Object(unsigned)))
}

/// Verify Ed25519 against an externally supplied trusted key, including issuer identity.
pub fn verify_legacy(record: &Value, trusted: &str) -> bool {
    let verify = || -> Option<()> {
        if record.get("issuer_key")?.as_str()? != trusted {
            return None;
        }
        let text = record.get("signature")?.as_str()?;
        let bytes = STANDARD.decode(text).ok()?;
        if bytes.len() != 64 {
            return None;
        }
        let signature = Signature::from_slice(&bytes).ok()?;
        let key = public_key(trusted).ok()?;
        key.verify_strict(legacy_unsigned(record).ok()?.as_bytes(), &signature)
            .ok()
    };
    verify().is_some()
}

/// Read the original Ed25519 SPKI PEM public-key format without changing its identity.
pub fn public_key(pem: &str) -> Result<VerifyingKey, String> {
    let body = pem
        .trim()
        .strip_prefix("-----BEGIN PUBLIC KEY-----")
        .ok_or("public key header")?
        .strip_suffix("-----END PUBLIC KEY-----")
        .ok_or("public key footer")?;
    let der = STANDARD
        .decode(body.split_whitespace().collect::<String>())
        .map_err(|e| e.to_string())?;
    if der.len() != 44 || der[..12] != ED25519_SPKI_PREFIX {
        return Err("not an Ed25519 SPKI key".into());
    }
    VerifyingKey::from_bytes(der[12..].try_into().unwrap()).map_err(|e| e.to_string())
}

fn write_canonical(
    v: &Value,
    depth: usize,
    skip_top_key: Option<&str>,
    out: &mut String,
) -> Result<(), String> {
    if depth > 128 {
        return Err("JSON nesting limit exceeded".into());
    }
    match v {
        Value::Null => out.push_str("[\"null\"]"),
        Value::Bool(b) => {
            out.push_str(if *b {
                "[\"bool\",true]"
            } else {
                "[\"bool\",false]"
            });
        }
        Value::String(s) => {
            out.push_str("[\"string\",\"");
            hex_into(s.as_bytes(), out);
            out.push_str("\"]");
        }
        Value::Number(n) => {
            let mut x = n.as_f64().ok_or("invalid number")?;
            if !x.is_finite() || (x.fract() == 0.0 && x.abs() > 9_007_199_254_740_991.0) {
                return Err("unsafe JSON number".into());
            }
            if x == 0.0 {
                x = 0.0;
            }
            out.push_str("[\"f64\",\"");
            hex_into(&x.to_bits().to_be_bytes(), out);
            out.push_str("\"]");
        }
        Value::Array(a) => {
            out.push_str("[\"array\",[");
            for (i, item) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canonical(item, depth + 1, None, out)?;
            }
            out.push_str("]]");
        }
        Value::Object(m) => {
            let mut entries: Vec<_> = m
                .iter()
                .filter(|(k, _)| skip_top_key.is_none_or(|skip| k.as_str() != skip))
                .collect();
            entries.sort_by(|(a, _), (b, _)| a.encode_utf16().cmp(b.encode_utf16()));
            out.push_str("[\"object\",[");
            for (i, (k, val)) in entries.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str("[\"");
                hex_into(k.as_bytes(), out);
                out.push_str("\",");
                write_canonical(val, depth + 1, None, out)?;
                out.push(']');
            }
            out.push_str("]]");
        }
    }
    Ok(())
}

/// Stream `kineti-canonical-v2` directly into one buffer, optionally omitting one top-level key.
pub(crate) fn canonical_excluding(
    value: &Value,
    skip_top_key: Option<&str>,
) -> Result<String, String> {
    let mut out = String::with_capacity(256);
    out.push_str("[\"kineti-canonical-v2\",");
    write_canonical(value, 0, skip_top_key, &mut out)?;
    out.push(']');
    Ok(out)
}

/// kineti-canonical-v2 typed ASCII tree; mirrors the existing cross-language code.
pub fn canonical(value: &Value) -> Result<String, String> {
    canonical_excluding(value, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixtures() -> Value {
        serde_json::from_str(include_str!("../tests/fixtures/legacy-golden.json")).unwrap()
    }
    #[test]
    fn genuine_legacy_signatures_and_exact_original_bytes() {
        let all = fixtures();
        for f in all["fixtures"].as_array().unwrap() {
            assert_eq!(
                legacy_unsigned(&f["record"]).unwrap(),
                f["unsigned"].as_str().unwrap(),
                "{}",
                f["name"]
            );
            assert!(
                verify_legacy(&f["record"], all["public_key"].as_str().unwrap()),
                "{}",
                f["name"]
            );
        }
    }
    #[test]
    fn altered_receipts_and_substituted_issuers_are_rejected() {
        let all = fixtures();
        for f in all["fixtures"].as_array().unwrap() {
            let mut r = f["record"].clone();
            r["extra"] = json!("altered");
            assert!(!verify_legacy(&r, all["public_key"].as_str().unwrap()));
            assert!(!verify_legacy(&f["record"], "untrusted issuer"));
            r = f["record"].clone();
            r["issuer_key"] = json!("substitution");
            assert!(!verify_legacy(&r, all["public_key"].as_str().unwrap()));
        }
    }
    #[test]
    fn native_canonical_matches_cross_language_golden_bytes() {
        for f in fixtures()["canonical"].as_array().unwrap() {
            assert_eq!(
                canonical(&f["value"]).unwrap(),
                f["expected"].as_str().unwrap()
            );
        }
        assert!(canonical(&json!(9_007_199_254_740_992u64)).is_err());
    }
}
