//! Crypto-agile issuer key management, RFC 9881 ML-DSA (FIPS 204) & legacy Ed25519 signing/verification.
//!
//! New repositories default to pure `ML-DSA-87` (NIST FIPS 204 / RFC 9881, Security Category 5,
//! CNSA 2.0 compliant). Verifiers support `ML-DSA-87`, `ML-DSA-65`, and read-only legacy `Ed25519`
//! so historical records remain verifiable without rewriting bytes (`G06`/`G11`).
use crate::{
    compat::{canonical_excluding, digest, ED25519_SPKI_PREFIX},
    store::{self, Error, Lock, Result},
};
use base64::{engine::general_purpose::STANDARD, Engine};
use ed25519_dalek::Signer as _;
use ml_dsa::{
    signature::rand_core::{TryCryptoRng, TryRng},
    EncodedSignature, EncodedVerifyingKey, Keypair, MlDsa65, MlDsa87, Seed, Signature as MlSig,
    SigningKey as MlSigningKey, VerifyingKey as MlVerifyingKey,
};
use serde_json::{json, Value};
use std::{fs, io, path::Path};
use zeroize::Zeroizing;

/// Deprecation warning emitted when an existing repository still uses a 256-bit ECC Ed25519 key.
pub const ED25519_DEPRECATION_WARNING: &str =
    "ed25519 is a deprecated 256-bit ECC key; run 'kineti key rotate --apply' to migrate to ml-dsa-87 (FIPS 204)";

// RFC 8410 Ed25519 PKCS#8 DER prefix (OID 1.3.101.112).
const ED25519_PKCS8_PREFIX: [u8; 16] = [
    0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20,
];

// RFC 9881 ML-DSA AlgorithmIdentifier SEQUENCE (parameters MUST be absent).
// OID 2.16.840.1.101.3.4.3.18 (id-ml-dsa-65) and .19 (id-ml-dsa-87).
const MLDSA65_ALGID: [u8; 13] = [
    0x30, 0x0b, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x03, 0x12,
];
const MLDSA87_ALGID: [u8; 13] = [
    0x30, 0x0b, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x03, 0x13,
];

// RFC 9881 Section 6 seed-only OneAsymmetricKey (54 bytes total DER: 22-byte header + 32-byte seed).
const MLDSA65_PKCS8_SEED_PREFIX: [u8; 22] = [
    0x30, 0x34, 0x02, 0x01, 0x00, 0x30, 0x0b, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04,
    0x03, 0x12, 0x04, 0x22, 0x80, 0x20,
];
const MLDSA87_PKCS8_SEED_PREFIX: [u8; 22] = [
    0x30, 0x34, 0x02, 0x01, 0x00, 0x30, 0x0b, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04,
    0x03, 0x13, 0x04, 0x22, 0x80, 0x20,
];

// RFC 9881 Section 4 SubjectPublicKeyInfo prefixes (22-byte header + raw FIPS 204 public key).
const MLDSA65_SPKI_PREFIX: [u8; 22] = [
    0x30, 0x82, 0x07, 0xb2, 0x30, 0x0b, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x03,
    0x12, 0x03, 0x82, 0x07, 0xa1, 0x00,
];
const MLDSA87_SPKI_PREFIX: [u8; 22] = [
    0x30, 0x82, 0x0a, 0x32, 0x30, 0x0b, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x03,
    0x13, 0x03, 0x82, 0x0a, 0x21, 0x00,
];

const MLDSA65_PUB_LEN: usize = 1952;
const MLDSA87_PUB_LEN: usize = 2592;
const MLDSA65_SIG_LEN: usize = 3309;
const MLDSA87_SIG_LEN: usize = 4627;
const MLDSA65_EXPANDED_LEN: usize = 4032;
const MLDSA87_EXPANDED_LEN: usize = 4896;

/// Supported digital signature algorithms for Kineti receipts, audit bundles, and baselines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SigningAlgorithm {
    /// NIST FIPS 204 / RFC 9881 ML-DSA-87 (Category 5, CNSA 2.0 default).
    MlDsa87,
    /// NIST FIPS 204 / RFC 9881 ML-DSA-65 (Category 3).
    MlDsa65,
    /// Legacy 256-bit ECC Ed25519 (retained for backwards compatibility; deprecated).
    Ed25519,
}

impl SigningAlgorithm {
    /// Canonical lowercase algorithm identifier stored in `"signature_algorithm"`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MlDsa87 => "ml-dsa-87",
            Self::MlDsa65 => "ml-dsa-65",
            Self::Ed25519 => "ed25519",
        }
    }

    /// Parse a post-quantum algorithm name accepted by `kineti key rotate --algorithm`.
    pub fn parse_pqc(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "ml-dsa-87" => Ok(Self::MlDsa87),
            "ml-dsa-65" => Ok(Self::MlDsa65),
            _ => store::fail(
                2,
                format!("unsupported PQC algorithm '{raw}'; expected 'ml-dsa-87' or 'ml-dsa-65'"),
            ),
        }
    }

    /// Returns `true` for NIST post-quantum algorithms (`ML-DSA-87` and `ML-DSA-65`).
    pub fn is_pqc(self) -> bool {
        matches!(self, Self::MlDsa87 | Self::MlDsa65)
    }

    /// Expected raw signature byte length for this algorithm.
    pub fn sig_len(self) -> usize {
        match self {
            Self::MlDsa87 => MLDSA87_SIG_LEN,
            Self::MlDsa65 => MLDSA65_SIG_LEN,
            Self::Ed25519 => 64,
        }
    }

    /// Human-readable description for Markdown summaries and CLI status output.
    pub fn label(self) -> &'static str {
        match self {
            Self::MlDsa87 => "`ml-dsa-87` (FIPS 204 PQC)",
            Self::MlDsa65 => "`ml-dsa-65` (FIPS 204 PQC)",
            Self::Ed25519 => {
                "`ed25519` (legacy 256-bit ECC — rotate with `kineti key rotate --apply`)"
            }
        }
    }
}

/// Verification policy controlling whether legacy 256-bit ECC (`Ed25519`) signatures are accepted.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct VerifyPolicy {
    /// When `true`, reject any non-PQC (`Ed25519`) key or signature (`exit 7`).
    pub require_pqc: bool,
}

impl VerifyPolicy {
    /// Policy requiring NIST post-quantum signatures (`ML-DSA-87` or `ML-DSA-65`).
    pub fn pqc_only() -> Self {
        Self { require_pqc: true }
    }
}

/// OS CSPRNG adapter backed by `/dev/urandom` for hedged FIPS 204 ML-DSA signing.
struct UrandomRng;

impl TryRng for UrandomRng {
    type Error = io::Error;

    fn try_next_u32(&mut self) -> std::result::Result<u32, Self::Error> {
        let mut buf = [0u8; 4];
        self.try_fill_bytes(&mut buf)?;
        Ok(u32::from_le_bytes(buf))
    }

    fn try_next_u64(&mut self) -> std::result::Result<u64, Self::Error> {
        let mut buf = [0u8; 8];
        self.try_fill_bytes(&mut buf)?;
        Ok(u64::from_le_bytes(buf))
    }

    fn try_fill_bytes(&mut self, dst: &mut [u8]) -> std::result::Result<(), Self::Error> {
        store::fill_os_random(dst)
    }
}

impl TryCryptoRng for UrandomRng {}

fn read_os_seed() -> Result<Zeroizing<[u8; 32]>> {
    let mut seed = Zeroizing::new([0u8; 32]);
    store::fill_os_random(&mut *seed)?;
    Ok(seed)
}

/// Format DER bytes as RFC 7468 PEM (64-character base64 line wrapping; single-line when <= 64 chars).
pub fn encode_pem(label: &str, der: &[u8]) -> String {
    let b64 = STANDARD.encode(der);
    let mut body = String::with_capacity(b64.len() + b64.len() / 64 + 1);
    for (idx, chunk) in b64.as_bytes().chunks(64).enumerate() {
        if idx > 0 {
            body.push('\n');
        }
        body.push_str(std::str::from_utf8(chunk).expect("base64 is ASCII"));
    }
    format!("-----BEGIN {label}-----\n{body}\n-----END {label}-----\n")
}

fn decode_pem(pem: &str, label: &str) -> std::result::Result<Vec<u8>, String> {
    let begin = format!("-----BEGIN {label}-----");
    let end = format!("-----END {label}-----");
    let body = pem
        .trim()
        .strip_prefix(&begin)
        .ok_or_else(|| format!("missing {label} header"))?
        .strip_suffix(&end)
        .ok_or_else(|| format!("missing {label} footer"))?;
    let compact: String = body.split_whitespace().collect();
    STANDARD.decode(compact).map_err(|e| e.to_string())
}

/// Parsed SPKI public key supporting `ML-DSA-87`, `ML-DSA-65`, and legacy `Ed25519`.
#[derive(Clone, Debug, PartialEq)]
pub enum PublicKey {
    /// FIPS 204 ML-DSA-87 verifying key.
    MlDsa87(Box<MlVerifyingKey<MlDsa87>>),
    /// FIPS 204 ML-DSA-65 verifying key.
    MlDsa65(Box<MlVerifyingKey<MlDsa65>>),
    /// Legacy Ed25519 verifying key.
    Ed25519(ed25519_dalek::VerifyingKey),
}

impl PublicKey {
    /// Parse an RFC 9881 (`ML-DSA-87`, `ML-DSA-65`) or RFC 8410 (`Ed25519`) SPKI PEM public key.
    pub fn parse_spki_pem(pem: &str) -> std::result::Result<Self, String> {
        let der = decode_pem(pem, "PUBLIC KEY")?;
        if der.len() == MLDSA87_SPKI_PREFIX.len() + MLDSA87_PUB_LEN
            && der.starts_with(&MLDSA87_SPKI_PREFIX)
        {
            let raw = EncodedVerifyingKey::<MlDsa87>::try_from(&der[MLDSA87_SPKI_PREFIX.len()..])
                .map_err(|_| "invalid ML-DSA-87 public key bytes".to_owned())?;
            return Ok(Self::MlDsa87(Box::new(MlVerifyingKey::<MlDsa87>::decode(
                &raw,
            ))));
        }
        if der.len() == MLDSA65_SPKI_PREFIX.len() + MLDSA65_PUB_LEN
            && der.starts_with(&MLDSA65_SPKI_PREFIX)
        {
            let raw = EncodedVerifyingKey::<MlDsa65>::try_from(&der[MLDSA65_SPKI_PREFIX.len()..])
                .map_err(|_| "invalid ML-DSA-65 public key bytes".to_owned())?;
            return Ok(Self::MlDsa65(Box::new(MlVerifyingKey::<MlDsa65>::decode(
                &raw,
            ))));
        }
        if der.len() == ED25519_SPKI_PREFIX.len() + 32 && der.starts_with(&ED25519_SPKI_PREFIX) {
            let bytes: [u8; 32] = der[ED25519_SPKI_PREFIX.len()..]
                .try_into()
                .map_err(|_| "invalid Ed25519 public key length".to_owned())?;
            let vk = ed25519_dalek::VerifyingKey::from_bytes(&bytes).map_err(|e| e.to_string())?;
            return Ok(Self::Ed25519(vk));
        }
        Err("unsupported SPKI public key (expected ML-DSA-87, ML-DSA-65, or Ed25519)".into())
    }

    /// Encode this public key in RFC 9881 / RFC 8410 SPKI DER bytes.
    pub fn to_spki_der(&self) -> Vec<u8> {
        match self {
            Self::MlDsa87(vk) => {
                let mut der = Vec::with_capacity(MLDSA87_SPKI_PREFIX.len() + MLDSA87_PUB_LEN);
                der.extend_from_slice(&MLDSA87_SPKI_PREFIX);
                der.extend_from_slice(vk.encode().as_slice());
                der
            }
            Self::MlDsa65(vk) => {
                let mut der = Vec::with_capacity(MLDSA65_SPKI_PREFIX.len() + MLDSA65_PUB_LEN);
                der.extend_from_slice(&MLDSA65_SPKI_PREFIX);
                der.extend_from_slice(vk.encode().as_slice());
                der
            }
            Self::Ed25519(vk) => {
                let mut der = Vec::with_capacity(ED25519_SPKI_PREFIX.len() + 32);
                der.extend_from_slice(&ED25519_SPKI_PREFIX);
                der.extend_from_slice(&vk.to_bytes());
                der
            }
        }
    }

    /// Encode this public key as RFC 7468 SPKI PEM.
    pub fn to_spki_pem(&self) -> String {
        encode_pem("PUBLIC KEY", &self.to_spki_der())
    }

    /// Return the algorithm of this public key.
    pub fn algorithm(&self) -> SigningAlgorithm {
        match self {
            Self::MlDsa87(_) => SigningAlgorithm::MlDsa87,
            Self::MlDsa65(_) => SigningAlgorithm::MlDsa65,
            Self::Ed25519(_) => SigningAlgorithm::Ed25519,
        }
    }

    /// Hex-encoded SHA-256 fingerprint of the canonical SPKI DER bytes.
    pub fn spki_sha256(&self) -> String {
        digest(self.to_spki_der())
    }

    /// Verify a raw signature over `message` (empty FIPS 204 context for ML-DSA; strict for Ed25519).
    pub fn verify(&self, message: &[u8], sig_bytes: &[u8]) -> bool {
        if sig_bytes.len() != self.algorithm().sig_len() {
            return false;
        }
        match self {
            Self::MlDsa87(vk) => {
                let Ok(enc) = EncodedSignature::<MlDsa87>::try_from(sig_bytes) else {
                    return false;
                };
                let Some(sig) = MlSig::<MlDsa87>::decode(&enc) else {
                    return false;
                };
                vk.verify_with_context(message, b"", &sig)
            }
            Self::MlDsa65(vk) => {
                let Ok(enc) = EncodedSignature::<MlDsa65>::try_from(sig_bytes) else {
                    return false;
                };
                let Some(sig) = MlSig::<MlDsa65>::decode(&enc) else {
                    return false;
                };
                vk.verify_with_context(message, b"", &sig)
            }
            Self::Ed25519(vk) => {
                let Ok(sig) = ed25519_dalek::Signature::from_slice(sig_bytes) else {
                    return false;
                };
                vk.verify_strict(message, &sig).is_ok()
            }
        }
    }
}

/// Parsed issuer private key supporting `ML-DSA-87`, `ML-DSA-65`, and legacy `Ed25519`.
pub enum PrivateKey {
    /// FIPS 204 ML-DSA-87 signing key (zeroized on drop).
    MlDsa87(Box<MlSigningKey<MlDsa87>>),
    /// FIPS 204 ML-DSA-65 signing key (zeroized on drop).
    MlDsa65(Box<MlSigningKey<MlDsa65>>),
    /// Legacy Ed25519 signing key.
    Ed25519(Box<ed25519_dalek::SigningKey>),
}

type MlDsaPrivateChoice<'a> = (Zeroizing<[u8; 32]>, Option<&'a [u8]>);

/// Minimal strict ASN.1 DER TLV parser for RFC 9881 `OneAsymmetricKey` validation.
fn parse_der_tlv(input: &[u8]) -> std::result::Result<(u8, &[u8], &[u8]), &'static str> {
    let (&tag, rest) = input.split_first().ok_or("truncated DER tag")?;
    let (&first_len, rest) = rest.split_first().ok_or("truncated DER length")?;
    let (len, rest) = if first_len < 0x80 {
        (usize::from(first_len), rest)
    } else {
        let count = usize::from(first_len & 0x7f);
        if count == 0 || count > 4 || rest.len() < count {
            return Err("invalid DER length encoding");
        }
        // Reject non-canonical leading zero in multi-byte length.
        if rest[0] == 0 {
            return Err("non-canonical DER length");
        }
        let mut len = 0usize;
        for &b in &rest[..count] {
            len = (len << 8) | usize::from(b);
        }
        if len < 0x80 {
            return Err("non-minimal DER length");
        }
        (len, &rest[count..])
    };
    if rest.len() < len {
        return Err("truncated DER value");
    }
    Ok((tag, &rest[..len], &rest[len..]))
}

/// Parse RFC 9881 Section 6 `ML-DSA-*-PrivateKey` CHOICE (`seed` or `both` with consistency check).
fn parse_mldsa_private_choice(
    alg: SigningAlgorithm,
    inner: &[u8],
) -> Result<MlDsaPrivateChoice<'_>> {
    let (choice_tag, choice_val, trailing) =
        parse_der_tlv(inner).map_err(|e| Error(3, format!("malformed ML-DSA private key: {e}")))?;
    if !trailing.is_empty() {
        return store::fail(3, "trailing bytes inside ML-DSA privateKey");
    }
    let expected_expanded = match alg {
        SigningAlgorithm::MlDsa87 => MLDSA87_EXPANDED_LEN,
        SigningAlgorithm::MlDsa65 => MLDSA65_EXPANDED_LEN,
        SigningAlgorithm::Ed25519 => unreachable!(),
    };
    match choice_tag {
        // RFC 9881: seed [0] IMPLICIT OCTET STRING (SIZE (32))
        0x80 => {
            if choice_val.len() != 32 {
                return store::fail(3, "ML-DSA private seed must be 32 bytes");
            }
            let mut seed = Zeroizing::new([0u8; 32]);
            seed.copy_from_slice(choice_val);
            Ok((seed, None))
        }
        // RFC 9881: both SEQUENCE { seed OCTET STRING (SIZE (32)), expandedKey OCTET STRING }
        0x30 => {
            let (s_tag, s_val, rest) = parse_der_tlv(choice_val)
                .map_err(|e| Error(3, format!("malformed ML-DSA both.seed: {e}")))?;
            let (e_tag, e_val, tail) = parse_der_tlv(rest)
                .map_err(|e| Error(3, format!("malformed ML-DSA both.expandedKey: {e}")))?;
            if s_tag != 0x04
                || s_val.len() != 32
                || e_tag != 0x04
                || e_val.len() != expected_expanded
                || !tail.is_empty()
            {
                return store::fail(3, "malformed RFC 9881 ML-DSA 'both' private key");
            }
            let mut seed = Zeroizing::new([0u8; 32]);
            seed.copy_from_slice(s_val);
            Ok((seed, Some(e_val)))
        }
        // RFC 9881: expandedKey OCTET STRING (rejected safely; avoids unchecked expanded-key decoding)
        0x04 => store::fail(
            3,
            "expanded-only ML-DSA private keys without seed are unsupported; export RFC 9881 seed or both format",
        ),
        _ => store::fail(3, "unsupported ML-DSA private key CHOICE tag"),
    }
}

impl PrivateKey {
    /// Generate a fresh private key using OS entropy from `/dev/urandom`.
    pub fn generate(alg: SigningAlgorithm) -> Result<Self> {
        let seed = read_os_seed()?;
        Ok(Self::from_seed_bytes(alg, &seed))
    }

    /// Deterministically derive a keypair from a 32-byte seed (used for RFC 9881 seed loading & tests).
    pub fn from_seed_bytes(alg: SigningAlgorithm, seed_bytes: &[u8; 32]) -> Self {
        match alg {
            SigningAlgorithm::MlDsa87 => {
                let mut seed = Seed::from(*seed_bytes);
                let sk = MlSigningKey::<MlDsa87>::from_seed(&seed);
                zeroize::Zeroize::zeroize(seed.as_mut_slice());
                Self::MlDsa87(Box::new(sk))
            }
            SigningAlgorithm::MlDsa65 => {
                let mut seed = Seed::from(*seed_bytes);
                let sk = MlSigningKey::<MlDsa65>::from_seed(&seed);
                zeroize::Zeroize::zeroize(seed.as_mut_slice());
                Self::MlDsa65(Box::new(sk))
            }
            SigningAlgorithm::Ed25519 => {
                Self::Ed25519(Box::new(ed25519_dalek::SigningKey::from_bytes(seed_bytes)))
            }
        }
    }

    /// Parse an RFC 9881 (`ML-DSA-87`, `ML-DSA-65`) or RFC 8410 (`Ed25519`) PKCS#8 PEM private key.
    pub fn parse_pkcs8_pem(pem: &str) -> Result<Self> {
        let der = decode_pem(pem, "PRIVATE KEY")
            .map_err(|e| Error(3, format!("invalid private key: {e}")))?;

        // Fast path: existing RFC 8410 Ed25519 PKCS#8 private key (48 bytes).
        if der.len() == ED25519_PKCS8_PREFIX.len() + 32 && der.starts_with(&ED25519_PKCS8_PREFIX) {
            let mut seed = Zeroizing::new([0u8; 32]);
            seed.copy_from_slice(&der[ED25519_PKCS8_PREFIX.len()..]);
            return Ok(Self::Ed25519(Box::new(
                ed25519_dalek::SigningKey::from_bytes(&seed),
            )));
        }

        // General RFC 9881 OneAsymmetricKey path (accepts seed-only or both with Section 8.2 check).
        let (seq_tag, seq_body, trailing) =
            parse_der_tlv(&der).map_err(|e| Error(3, format!("invalid PKCS#8 DER: {e}")))?;
        if seq_tag != 0x30 || !trailing.is_empty() {
            return store::fail(3, "unsupported issuer private-key format");
        }
        let (ver_tag, ver_val, rest) = parse_der_tlv(seq_body)
            .map_err(|e| Error(3, format!("invalid PKCS#8 version: {e}")))?;
        if ver_tag != 0x02 || !(ver_val == [0x00] || ver_val == [0x01]) {
            return store::fail(3, "unsupported PKCS#8 version");
        }
        let (alg_tag, alg_body, rest) =
            parse_der_tlv(rest).map_err(|e| Error(3, format!("invalid PKCS#8 algorithm: {e}")))?;
        if alg_tag != 0x30 {
            return store::fail(3, "unsupported issuer private-key format");
        }
        let mut full_alg = Vec::with_capacity(2 + alg_body.len());
        full_alg.push(0x30);
        if alg_body.len() >= 0x80 {
            return store::fail(3, "unsupported issuer private-key format");
        }
        full_alg.push(alg_body.len() as u8);
        full_alg.extend_from_slice(alg_body);

        let alg = if full_alg == MLDSA87_ALGID {
            SigningAlgorithm::MlDsa87
        } else if full_alg == MLDSA65_ALGID {
            SigningAlgorithm::MlDsa65
        } else {
            return store::fail(3, "unsupported issuer private-key format");
        };

        let (pk_tag, pk_octets, _optional_attrs) =
            parse_der_tlv(rest).map_err(|e| Error(3, format!("invalid PKCS#8 privateKey: {e}")))?;
        if pk_tag != 0x04 {
            return store::fail(3, "invalid PKCS#8 privateKey OCTET STRING");
        }
        let (seed, maybe_expanded) = parse_mldsa_private_choice(alg, pk_octets)?;
        let key = Self::from_seed_bytes(alg, &seed);

        // RFC 9881 Section 8.2 mandatory seed-vs-expanded consistency test when 'both' is supplied.
        if let Some(provided_expanded) = maybe_expanded {
            #[allow(deprecated)]
            let matches = match &key {
                Self::MlDsa87(sk) => {
                    let mut derived = sk.expanded_key().to_expanded();
                    let ok = derived.as_slice() == provided_expanded;
                    zeroize::Zeroize::zeroize(derived.as_mut_slice());
                    ok
                }
                Self::MlDsa65(sk) => {
                    let mut derived = sk.expanded_key().to_expanded();
                    let ok = derived.as_slice() == provided_expanded;
                    zeroize::Zeroize::zeroize(derived.as_mut_slice());
                    ok
                }
                Self::Ed25519(_) => false,
            };
            if !matches {
                return store::fail(
                    3,
                    "ML-DSA private key failed RFC 9881 Section 8.2 seed consistency check",
                );
            }
        }
        Ok(key)
    }

    /// Encode this private key in RFC 9881 seed-only PKCS#8 PEM (54B DER for ML-DSA, 48B for Ed25519).
    pub fn to_pkcs8_pem(&self) -> String {
        let mut der = match self {
            Self::MlDsa87(sk) => {
                let mut v = Vec::with_capacity(MLDSA87_PKCS8_SEED_PREFIX.len() + 32);
                v.extend_from_slice(&MLDSA87_PKCS8_SEED_PREFIX);
                v.extend_from_slice(sk.as_seed().as_slice());
                v
            }
            Self::MlDsa65(sk) => {
                let mut v = Vec::with_capacity(MLDSA65_PKCS8_SEED_PREFIX.len() + 32);
                v.extend_from_slice(&MLDSA65_PKCS8_SEED_PREFIX);
                v.extend_from_slice(sk.as_seed().as_slice());
                v
            }
            Self::Ed25519(sk) => {
                let mut v = Vec::with_capacity(ED25519_PKCS8_PREFIX.len() + 32);
                v.extend_from_slice(&ED25519_PKCS8_PREFIX);
                v.extend_from_slice(&sk.to_bytes());
                v
            }
        };
        let pem = encode_pem("PRIVATE KEY", &der);
        zeroize::Zeroize::zeroize(&mut der);
        pem
    }

    /// Derive the corresponding SPKI [`PublicKey`].
    pub fn public_key(&self) -> PublicKey {
        match self {
            Self::MlDsa87(sk) => PublicKey::MlDsa87(Box::new(sk.verifying_key())),
            Self::MlDsa65(sk) => PublicKey::MlDsa65(Box::new(sk.verifying_key())),
            Self::Ed25519(sk) => PublicKey::Ed25519(sk.verifying_key()),
        }
    }

    /// Return the algorithm of this private key.
    pub fn algorithm(&self) -> SigningAlgorithm {
        match self {
            Self::MlDsa87(_) => SigningAlgorithm::MlDsa87,
            Self::MlDsa65(_) => SigningAlgorithm::MlDsa65,
            Self::Ed25519(_) => SigningAlgorithm::Ed25519,
        }
    }

    /// Sign `message` (hedged FIPS 204 Algorithm 2 with empty context for ML-DSA; RFC 8032 for Ed25519).
    pub fn sign(&self, message: &[u8]) -> Result<Vec<u8>> {
        let mut rng = UrandomRng;
        match self {
            Self::MlDsa87(sk) => {
                let sig = sk
                    .expanded_key()
                    .sign_randomized(message, b"", &mut rng)
                    .map_err(|_| Error(3, "ML-DSA-87 signing failed".into()))?;
                Ok(sig.encode().as_slice().to_vec())
            }
            Self::MlDsa65(sk) => {
                let sig = sk
                    .expanded_key()
                    .sign_randomized(message, b"", &mut rng)
                    .map_err(|_| Error(3, "ML-DSA-65 signing failed".into()))?;
                Ok(sig.encode().as_slice().to_vec())
            }
            Self::Ed25519(sk) => Ok(sk.sign(message).to_bytes().to_vec()),
        }
    }
}

/// Load the project's issuer keypair from `.kineti/evidence-issuer.pem[.private]`, creating a fresh
/// FIPS 204 `ML-DSA-87` keypair if neither file exists.
pub fn load_or_create_issuer(root: &Path) -> Result<(PrivateKey, String)> {
    let pubpath = root.join(".kineti/evidence-issuer.pem");
    let private = root.join(".kineti/evidence-issuer.pem.private");
    let _lock = Lock::take(&root.join(".kineti/evidence-issuer.pem.init.lock"))?;
    if !pubpath.exists() && !private.exists() {
        let key = PrivateKey::generate(SigningAlgorithm::MlDsa87)?;
        let priv_pem = Zeroizing::new(key.to_pkcs8_pem());
        let pub_pem = key.public_key().to_spki_pem();
        store::atomic(&private, priv_pem.as_bytes())?;
        store::atomic(&pubpath, pub_pem.as_bytes())?;
        return Ok((key, pub_pem));
    }
    if fs::symlink_metadata(&pubpath).is_err() || fs::symlink_metadata(&private).is_err() {
        return store::fail(
            3,
            "incomplete issuer identity; preserve originals and use reviewed recovery",
        );
    }
    let raw = Zeroizing::new(store::read_text_nofollow(&private)?);
    let key = PrivateKey::parse_pkcs8_pem(&raw)?;
    let public = store::read_text_nofollow(&pubpath)?;
    let parsed_pub = PublicKey::parse_spki_pem(&public).map_err(|e| Error(3, e))?;
    if parsed_pub != key.public_key() {
        return store::fail(3, "issuer keys do not match");
    }
    Ok((key, public))
}

fn unsigned_canonical(value: &Value) -> Result<String> {
    if !value.is_object() {
        return store::fail(7, "signed object required");
    }
    canonical_excluding(value, Some("signature")).map_err(|e| Error(7, e))
}

/// Ensure `pem` parses as a post-quantum SPKI public key, returning exit `7` with the flag name on failure.
pub(crate) fn require_pqc_spki_pem(pem: &str, flag_name: &str) -> Result<()> {
    match PublicKey::parse_spki_pem(pem) {
        Ok(pk) if pk.algorithm().is_pqc() => Ok(()),
        Ok(_) => store::fail(
            7,
            format!(
                "legacy Ed25519 {} rejected by PQC policy; rotate key with 'kineti key rotate --apply'",
                flag_name.trim_start_matches("--").replace('-', " ")
            ),
        ),
        Err(_) => store::fail(7, format!("invalid {flag_name} SPKI PEM")),
    }
}

/// Sign a canonical-v2 JSON object with an already-loaded issuer key, optionally refusing legacy non-PQC keys (`exit 3`).
pub(crate) fn sign_canonical_v2_with_key(
    key: &PrivateKey,
    public: &str,
    value: &mut Value,
    require_pqc: bool,
) -> Result<String> {
    if !value.is_object() {
        return store::fail(7, "receipt object required");
    }
    if require_pqc && !key.algorithm().is_pqc() {
        return store::fail(
            3,
            "legacy Ed25519 issuer key rejected by PQC policy; run 'kineti key rotate --apply' to migrate to ml-dsa-87",
        );
    }
    value["encoding"] = json!("kineti-canonical-v2");
    value["signature_algorithm"] = json!(key.algorithm().as_str());
    value["issuer_key"] = json!(public);
    let payload = unsigned_canonical(value)?;
    let sig_bytes = key.sign(payload.as_bytes())?;
    let sig = STANDARD.encode(&sig_bytes);
    value["signature"] = json!(sig);
    Ok(sig)
}

/// Sign a canonical-v2 JSON object with the project's active issuer key (`ML-DSA-87`, `ML-DSA-65`, or legacy `Ed25519`).
pub fn sign_canonical_v2(root: &Path, value: &mut Value) -> Result<String> {
    sign_canonical_v2_with_policy(root, value, false)
}

/// Sign a canonical-v2 JSON object, optionally refusing legacy non-PQC issuer keys (`exit 3`).
pub fn sign_canonical_v2_with_policy(
    root: &Path,
    value: &mut Value,
    require_pqc: bool,
) -> Result<String> {
    if !value.is_object() {
        return store::fail(7, "receipt object required");
    }
    let (key, public) = load_or_create_issuer(root)?;
    sign_canonical_v2_with_key(&key, &public, value, require_pqc)
}

/// Verify a `kineti-canonical-v2` signature using an already-parsed trusted `PublicKey`.
pub(crate) fn verify_canonical_v2_with_key(
    value: &Value,
    key: &PublicKey,
    trusted_pem: &str,
    policy: VerifyPolicy,
) -> std::result::Result<SigningAlgorithm, &'static str> {
    let obj = value.as_object().ok_or("object_required")?;
    if obj.get("encoding").and_then(Value::as_str) != Some("kineti-canonical-v2") {
        return Err("invalid_encoding");
    }
    if obj.get("issuer_key").and_then(Value::as_str) != Some(trusted_pem) {
        return Err("issuer_mismatch");
    }
    let alg = key.algorithm();
    if policy.require_pqc && !alg.is_pqc() {
        return Err("pqc_required");
    }

    // Prevent algorithm-downgrade or substitution attacks:
    // - ML-DSA objects MUST carry matching `signature_algorithm`.
    // - Pre-PQC Ed25519 objects may omit `signature_algorithm` or set `"ed25519"`.
    match obj.get("signature_algorithm") {
        Some(v) => {
            if v.as_str() != Some(alg.as_str()) {
                return Err("algorithm_mismatch");
            }
        }
        None => {
            if alg != SigningAlgorithm::Ed25519 {
                return Err("missing_signature_algorithm");
            }
        }
    }

    let sig_b64 = obj
        .get("signature")
        .and_then(Value::as_str)
        .ok_or("missing_signature")?;
    let sig_bytes = STANDARD.decode(sig_b64).map_err(|_| "invalid_base64")?;
    if sig_bytes.len() != alg.sig_len() {
        return Err("invalid_signature_encoding");
    }

    let payload = unsigned_canonical(value).map_err(|_| "canonical_failed")?;
    if key.verify(payload.as_bytes(), &sig_bytes) {
        Ok(alg)
    } else {
        Err("signature_invalid")
    }
}

/// Verify a `kineti-canonical-v2` signature against `trusted_pem`, returning the verified algorithm
/// or an explicit reason code on failure.
pub fn verify_canonical_v2_detailed(
    value: &Value,
    trusted_pem: &str,
    policy: VerifyPolicy,
) -> std::result::Result<SigningAlgorithm, &'static str> {
    let obj = value.as_object().ok_or("object_required")?;
    if obj.get("encoding").and_then(Value::as_str) != Some("kineti-canonical-v2") {
        return Err("invalid_encoding");
    }
    if obj.get("issuer_key").and_then(Value::as_str) != Some(trusted_pem) {
        return Err("issuer_mismatch");
    }
    let key = PublicKey::parse_spki_pem(trusted_pem).map_err(|_| "unsupported_public_key")?;
    verify_canonical_v2_with_key(value, &key, trusted_pem, policy)
}

/// Verify a `kineti-canonical-v2` signature against `trusted_pem` under `policy`.
pub fn verify_canonical_v2(value: &Value, trusted_pem: &str, policy: VerifyPolicy) -> bool {
    verify_canonical_v2_detailed(value, trusted_pem, policy).is_ok()
}

/// Read optional `"require_pqc_signatures"` boolean from an already-loaded `.kineti/gate.json` value.
pub fn policy_require_pqc_signatures(policy: &Value) -> Result<bool> {
    match policy.get("require_pqc_signatures") {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => store::fail(2, "gate.json require_pqc_signatures must be a boolean"),
    }
}

/// Read optional `"require_pqc_signatures"` boolean from `.kineti/gate.json` on disk (defaults to `false`).
pub fn configured_require_pqc_signatures(root: &Path) -> Result<bool> {
    let gate_path = root.join(".kineti/gate.json");
    if fs::symlink_metadata(&gate_path).is_err() {
        return Ok(false);
    }
    let config = store::read(&gate_path)?;
    policy_require_pqc_signatures(&config)
}

/// Inspect active issuer key status, archived keys, and PQC enforcement policy (read-only).
pub fn key_status(root: &Path) -> Result<Value> {
    let pubpath = root.join(".kineti/evidence-issuer.pem");
    let privpath = root.join(".kineti/evidence-issuer.pem.private");
    let require_pqc_policy = configured_require_pqc_signatures(root)?;

    let mut archived = Vec::new();
    let keys_dir = root.join(".kineti/keys");
    if let Ok(entries) = fs::read_dir(&keys_dir) {
        let mut names: Vec<_> = entries
            .filter_map(|e| e.ok())
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                if name.ends_with(".pem") {
                    Some((name, e.path()))
                } else {
                    None
                }
            })
            .collect();
        names.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, path) in names {
            if let Ok(pem) = store::read_text_nofollow(&path) {
                if let Ok(pk) = PublicKey::parse_spki_pem(&pem) {
                    archived.push(json!({
                        "file": format!(".kineti/keys/{name}"),
                        "algorithm": pk.algorithm().as_str(),
                        "pqc": pk.algorithm().is_pqc(),
                        "fingerprint_sha256": pk.spki_sha256(),
                    }));
                }
            }
        }
    }

    let pub_exists = fs::symlink_metadata(&pubpath).is_ok();
    let priv_exists = fs::symlink_metadata(&privpath).is_ok();
    if !pub_exists && !priv_exists {
        return Ok(json!({
            "initialized": false,
            "default_new_algorithm": SigningAlgorithm::MlDsa87.as_str(),
            "require_pqc_signatures": require_pqc_policy,
            "archived_keys": archived,
            "note": "No issuer keypair created yet; first signed command will generate an RFC 9881 ML-DSA-87 keypair.",
        }));
    }
    if !pub_exists || !priv_exists {
        return store::fail(
            3,
            "incomplete issuer identity; preserve originals and use reviewed recovery",
        );
    }

    let pub_pem = store::read_text_nofollow(&pubpath)?;
    let pk = PublicKey::parse_spki_pem(&pub_pem).map_err(|e| Error(3, e))?;
    let alg = pk.algorithm();
    let warning = if alg.is_pqc() {
        Value::Null
    } else {
        json!(ED25519_DEPRECATION_WARNING)
    };

    Ok(json!({
        "initialized": true,
        "public_key_path": ".kineti/evidence-issuer.pem",
        "algorithm": alg.as_str(),
        "pqc": alg.is_pqc(),
        "fingerprint_sha256": pk.spki_sha256(),
        "deprecation_warning": warning,
        "require_pqc_signatures": require_pqc_policy,
        "archived_keys": archived,
    }))
}

/// Preview or apply rotation of the project's issuer keypair to a post-quantum ML-DSA algorithm.
///
/// Archives the previous public and private keys under `.kineti/keys/` (`0o600` owner-only, never
/// deleted) so historical receipts remain verifiable, and appends a rotation entry to
/// `.kineti/key-rotations.jsonl`.
pub fn key_rotate(root: &Path, target_alg: SigningAlgorithm, apply: bool) -> Result<Value> {
    if !target_alg.is_pqc() {
        return store::fail(
            2,
            "key rotation target must be a post-quantum algorithm ('ml-dsa-87' or 'ml-dsa-65')",
        );
    }
    let pubpath = root.join(".kineti/evidence-issuer.pem");
    let privpath = root.join(".kineti/evidence-issuer.pem.private");
    let pub_exists = fs::symlink_metadata(&pubpath).is_ok();
    let priv_exists = fs::symlink_metadata(&privpath).is_ok();
    if pub_exists != priv_exists {
        return store::fail(
            3,
            "incomplete issuer identity; preserve originals and use reviewed recovery",
        );
    }

    let prior = if pub_exists {
        let pub_pem = store::read_text_nofollow(&pubpath)?;
        let priv_pem = Zeroizing::new(store::read_text_nofollow(&privpath)?);
        let parsed_pub = PublicKey::parse_spki_pem(&pub_pem).map_err(|e| Error(3, e))?;
        let parsed_priv = PrivateKey::parse_pkcs8_pem(&priv_pem)?;
        if parsed_pub != parsed_priv.public_key() {
            return store::fail(3, "issuer keys do not match");
        }
        let fp = parsed_pub.spki_sha256();
        let fp16 = &fp[..16];
        let base_name = format!("retired-{}-{fp16}", parsed_pub.algorithm().as_str());
        Some((
            parsed_pub.algorithm(),
            fp,
            pub_pem,
            priv_pem,
            format!(".kineti/keys/{base_name}.pem"),
            format!(".kineti/keys/{base_name}.pem.private"),
        ))
    } else {
        None
    };

    if !apply {
        return Ok(json!({
            "applied": false,
            "preview": true,
            "target_algorithm": target_alg.as_str(),
            "prior_key": prior.as_ref().map(|(alg, fp, _, _, archive_pub, archive_priv)| json!({
                "algorithm": alg.as_str(),
                "fingerprint_sha256": fp,
                "archive_public_path": archive_pub,
                "archive_private_path": archive_priv,
            })),
            "next_steps": [
                format!("Re-run 'kineti key rotate --algorithm {} --apply' to archive the prior key and generate the new PQC keypair.", target_alg.as_str()),
                "Update any CI --trusted-producer-key / --trusted-baseline-key pins to the new .kineti/evidence-issuer.pem.",
                "Set \"require_pqc_signatures\": true in base-branch .kineti/gate.json to fail closed on legacy Ed25519 signatures."
            ]
        }));
    }

    let _lock = Lock::take(&root.join(".kineti/evidence-issuer.pem.init.lock"))?;
    let mut archive_info = Value::Null;
    if let Some((old_alg, old_fp, old_pub_pem, old_priv_pem, archive_pub_rel, archive_priv_rel)) =
        prior
    {
        let mut archive_pub = root.join(&archive_pub_rel);
        let mut archive_priv = root.join(&archive_priv_rel);
        let mut final_pub_rel = archive_pub_rel;
        let mut final_priv_rel = archive_priv_rel;
        if fs::symlink_metadata(&archive_pub).is_ok() || fs::symlink_metadata(&archive_priv).is_ok()
        {
            let suffix = store::nonce()?;
            final_pub_rel = format!(
                ".kineti/keys/retired-{}-{}-{suffix}.pem",
                old_alg.as_str(),
                &old_fp[..16]
            );
            final_priv_rel = format!("{final_pub_rel}.private");
            archive_pub = root.join(&final_pub_rel);
            archive_priv = root.join(&final_priv_rel);
        }
        store::atomic(&archive_priv, old_priv_pem.as_bytes())?;
        store::atomic(&archive_pub, old_pub_pem.as_bytes())?;
        archive_info = json!({
            "algorithm": old_alg.as_str(),
            "fingerprint_sha256": old_fp,
            "archive_public_path": final_pub_rel,
            "archive_private_path": final_priv_rel,
        });
    }

    let new_key = PrivateKey::generate(target_alg)?;
    let new_priv_pem = Zeroizing::new(new_key.to_pkcs8_pem());
    let new_pub = new_key.public_key();
    let new_pub_pem = new_pub.to_spki_pem();
    let new_fp = new_pub.spki_sha256();
    store::atomic(&privpath, new_priv_pem.as_bytes())?;
    store::atomic(&pubpath, new_pub_pem.as_bytes())?;

    let event = json!({
        "at": store::now(),
        "event": "issuer_key_rotated",
        "prior_key": archive_info,
        "new_algorithm": target_alg.as_str(),
        "new_fingerprint_sha256": new_fp,
    });
    store::append(&root.join(".kineti/key-rotations.jsonl"), &event)?;

    Ok(json!({
        "applied": true,
        "public_key_path": ".kineti/evidence-issuer.pem",
        "algorithm": target_alg.as_str(),
        "pqc": true,
        "fingerprint_sha256": new_fp,
        "prior_key": archive_info,
        "rotation_log": ".kineti/key-rotations.jsonl",
        "next_steps": [
            "Update any CI --trusted-producer-key / --trusted-baseline-key pins to the new .kineti/evidence-issuer.pem.",
            "Set \"require_pqc_signatures\": true in base-branch .kineti/gate.json to fail closed on legacy Ed25519 signatures."
        ]
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::TestFixture;

    struct Fixture(TestFixture);
    impl Fixture {
        fn new() -> Self {
            Self(TestFixture::with_kineti_dir())
        }
    }
    impl std::ops::Deref for Fixture {
        type Target = std::path::Path;
        fn deref(&self) -> &Self::Target {
            &self.0 .0
        }
    }

    #[test]
    fn rfc9881_seed_pkcs8_and_spki_match_official_golden_vectors() {
        let seed: [u8; 32] = core::array::from_fn(|i| i as u8);

        // RFC 9881 Appendix C.1.2.1 (ML-DSA-65 seed-only PKCS#8)
        let sk65 = PrivateKey::from_seed_bytes(SigningAlgorithm::MlDsa65, &seed);
        let expected_priv65 = "-----BEGIN PRIVATE KEY-----\n\
MDQCAQAwCwYJYIZIAWUDBAMSBCKAIAABAgMEBQYHCAkKCwwNDg8QERITFBUWFxgZ\n\
GhscHR4f\n\
-----END PRIVATE KEY-----\n";
        assert_eq!(sk65.to_pkcs8_pem(), expected_priv65);
        let reparsed65 = PrivateKey::parse_pkcs8_pem(expected_priv65).unwrap();
        assert_eq!(reparsed65.public_key(), sk65.public_key());
        assert!(sk65
            .public_key()
            .to_spki_pem()
            .starts_with("-----BEGIN PUBLIC KEY-----\nMIIHsjALBglghkgBZQMEAxIDggehAEhoPZGXjjHr"));

        // RFC 9881 Appendix C.1.3.1 (ML-DSA-87 seed-only PKCS#8)
        let sk87 = PrivateKey::from_seed_bytes(SigningAlgorithm::MlDsa87, &seed);
        let expected_priv87 = "-----BEGIN PRIVATE KEY-----\n\
MDQCAQAwCwYJYIZIAWUDBAMTBCKAIAABAgMEBQYHCAkKCwwNDg8QERITFBUWFxgZ\n\
GhscHR4f\n\
-----END PRIVATE KEY-----\n";
        assert_eq!(sk87.to_pkcs8_pem(), expected_priv87);
        let reparsed87 = PrivateKey::parse_pkcs8_pem(expected_priv87).unwrap();
        assert_eq!(reparsed87.public_key(), sk87.public_key());
        assert!(sk87
            .public_key()
            .to_spki_pem()
            .starts_with("-----BEGIN PUBLIC KEY-----\nMIIKMjALBglghkgBZQMEAxMDggohAJeSvOwvJDBo"));

        // SPKI PEM round-trip for ML-DSA-87, ML-DSA-65, and Ed25519
        for alg in [
            SigningAlgorithm::MlDsa87,
            SigningAlgorithm::MlDsa65,
            SigningAlgorithm::Ed25519,
        ] {
            let sk = PrivateKey::from_seed_bytes(alg, &seed);
            let pk = sk.public_key();
            let pem = pk.to_spki_pem();
            let decoded = PublicKey::parse_spki_pem(&pem).unwrap();
            assert_eq!(decoded, pk);
            assert_eq!(decoded.algorithm(), alg);
            let sig = sk.sign(b"kineti pqc test payload").unwrap();
            assert_eq!(sig.len(), alg.sig_len());
            assert!(decoded.verify(b"kineti pqc test payload", &sig));
            assert!(!decoded.verify(b"tampered payload", &sig));
        }
    }

    #[test]
    fn rfc9881_both_format_enforces_section_8_2_seed_consistency() {
        let seed: [u8; 32] = [0x42; 32];
        let sk = PrivateKey::from_seed_bytes(SigningAlgorithm::MlDsa87, &seed);
        #[allow(deprecated)]
        let expanded = match &sk {
            PrivateKey::MlDsa87(k) => k.expanded_key().to_expanded(),
            _ => unreachable!(),
        };

        fn build_both_pem(seed: &[u8; 32], expanded: &[u8]) -> String {
            // SEQUENCE { OCTET STRING(32), OCTET STRING(4896) }
            let mut both = Vec::new();
            both.push(0x04);
            both.push(0x20);
            both.extend_from_slice(seed);
            both.push(0x04);
            both.push(0x82);
            both.extend_from_slice(&(expanded.len() as u16).to_be_bytes());
            both.extend_from_slice(expanded);

            let mut choice = Vec::new();
            choice.push(0x30);
            choice.push(0x82);
            choice.extend_from_slice(&(both.len() as u16).to_be_bytes());
            choice.extend_from_slice(&both);

            let mut pk_octets = Vec::new();
            pk_octets.push(0x04);
            pk_octets.push(0x82);
            pk_octets.extend_from_slice(&(choice.len() as u16).to_be_bytes());
            pk_octets.extend_from_slice(&choice);

            let mut body = Vec::new();
            body.extend_from_slice(&[0x02, 0x01, 0x00]);
            body.extend_from_slice(&MLDSA87_ALGID);
            body.extend_from_slice(&pk_octets);

            let mut der = Vec::new();
            der.push(0x30);
            der.push(0x82);
            der.extend_from_slice(&(body.len() as u16).to_be_bytes());
            der.extend_from_slice(&body);
            encode_pem("PRIVATE KEY", &der)
        }

        let valid_both = build_both_pem(&seed, expanded.as_slice());
        let parsed = PrivateKey::parse_pkcs8_pem(&valid_both).unwrap();
        assert_eq!(parsed.public_key(), sk.public_key());

        let mut bad_expanded = expanded.as_slice().to_vec();
        bad_expanded[0] ^= 0xff;
        let inconsistent_both = build_both_pem(&seed, &bad_expanded);
        let err = PrivateKey::parse_pkcs8_pem(&inconsistent_both)
            .err()
            .unwrap();
        assert_eq!(err.0, 3);
        assert!(err.1.contains("consistency"), "{}", err.1);
    }

    #[test]
    fn canonical_v2_blocks_downgrade_substitution_and_enforces_pqc_policy() {
        let fx = Fixture::new();

        // Fresh repo generates ML-DSA-87 by default.
        let mut doc = json!({"schema": "kineti-pr-audit-v1", "verdict": "passed"});
        let _ = sign_canonical_v2(&fx.0, &mut doc).unwrap();
        let pub_pem = fs::read_to_string(fx.0.join(".kineti/evidence-issuer.pem")).unwrap();
        assert_eq!(doc["signature_algorithm"], "ml-dsa-87");
        assert!(verify_canonical_v2(&doc, &pub_pem, VerifyPolicy::default()));
        assert!(verify_canonical_v2(
            &doc,
            &pub_pem,
            VerifyPolicy::pqc_only()
        ));

        // Stripping signature_algorithm on an ML-DSA-87 document MUST fail.
        let mut stripped = doc.clone();
        stripped
            .as_object_mut()
            .unwrap()
            .shift_remove("signature_algorithm");
        assert!(!verify_canonical_v2(
            &stripped,
            &pub_pem,
            VerifyPolicy::default()
        ));

        // Algorithm mismatch MUST fail.
        let mut mismatched = doc.clone();
        mismatched["signature_algorithm"] = json!("ml-dsa-65");
        assert!(!verify_canonical_v2(
            &mismatched,
            &pub_pem,
            VerifyPolicy::default()
        ));

        // Legacy Ed25519 repo continues working under default policy, rejected under require_pqc.
        let ed_fx = Fixture::new();
        let ed_key = PrivateKey::generate(SigningAlgorithm::Ed25519).unwrap();
        let ed_pub = ed_key.public_key().to_spki_pem();
        store::atomic(
            &ed_fx.0.join(".kineti/evidence-issuer.pem.private"),
            ed_key.to_pkcs8_pem().as_bytes(),
        )
        .unwrap();
        store::atomic(
            &ed_fx.0.join(".kineti/evidence-issuer.pem"),
            ed_pub.as_bytes(),
        )
        .unwrap();

        let mut ed_doc = json!({"schema": "kineti-pr-audit-v1", "verdict": "passed"});
        let _ = sign_canonical_v2(&ed_fx.0, &mut ed_doc).unwrap();
        assert_eq!(ed_doc["signature_algorithm"], "ed25519");
        assert!(verify_canonical_v2(
            &ed_doc,
            &ed_pub,
            VerifyPolicy::default()
        ));
        assert_eq!(
            verify_canonical_v2_detailed(&ed_doc, &ed_pub, VerifyPolicy::pqc_only()),
            Err("pqc_required")
        );

        // Key rotation archives Ed25519 key and moves active issuer to ML-DSA-87.
        let preview = key_rotate(&ed_fx.0, SigningAlgorithm::MlDsa87, false).unwrap();
        assert_eq!(preview["applied"], false);
        let applied = key_rotate(&ed_fx.0, SigningAlgorithm::MlDsa87, true).unwrap();
        assert_eq!(applied["applied"], true);
        assert_eq!(applied["algorithm"], "ml-dsa-87");
        let archived_rel = applied["prior_key"]["archive_public_path"]
            .as_str()
            .unwrap();
        let archived_pem = fs::read_to_string(ed_fx.0.join(archived_rel)).unwrap();
        assert!(verify_canonical_v2(
            &ed_doc,
            &archived_pem,
            VerifyPolicy::default()
        ));

        let mut rotated_doc = json!({"schema": "kineti-pr-audit-v1", "verdict": "passed"});
        let _ = sign_canonical_v2_with_policy(&ed_fx.0, &mut rotated_doc, true).unwrap();
        let new_pub = fs::read_to_string(ed_fx.0.join(".kineti/evidence-issuer.pem")).unwrap();
        assert!(verify_canonical_v2(
            &rotated_doc,
            &new_pub,
            VerifyPolicy::pqc_only()
        ));
    }
}
