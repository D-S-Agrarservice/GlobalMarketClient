use std::hash::{BuildHasher, Hasher};

fn main() {
    tauri_build::build();
    emit_signing_key();

    // Link the Windows SxS Common-Controls v6 manifest (`resource.lib`) into test binaries too,
    // otherwise Windows loads legacy ComCtl32 v5.82 and fails with STATUS_ENTRYPOINT_NOT_FOUND (0xc0000139).
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        if let Ok(out_dir) = std::env::var("OUT_DIR") {
            let resource_lib = std::path::Path::new(&out_dir).join("resource.lib");
            if resource_lib.exists() {
                println!("cargo:rustc-link-arg-tests={}", resource_lib.display());
            }
        }
    }
}

/// Writes `OUT_DIR/signing_key.rs` for `src/api/signing.rs` from `GM_SIGNING_KEY_ID` and
/// `GM_SIGNING_SECRET` (the per-release request signing key from the server admin, a CI secret).
/// The secret is stored as two random-masked halves, never in plain form. Without both variables
/// the build is unsigned. Error messages never contain the secret.
fn emit_signing_key() {
    println!("cargo:rerun-if-env-changed=GM_SIGNING_KEY_ID");
    println!("cargo:rerun-if-env-changed=GM_SIGNING_SECRET");
    let read = |name: &str| {
        std::env::var(name)
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    };
    let code = match (read("GM_SIGNING_KEY_ID"), read("GM_SIGNING_SECRET")) {
        (None, None) => "const SIGNING_KEY_ID: Option<&str> = None;\n\
             static SIGNING_KEY_A: [u8; 0] = [];\n\
             static SIGNING_KEY_B: [u8; 0] = [];\n"
            .to_string(),
        (Some(key_id), Some(secret)) => {
            let valid_id = key_id.len() <= 32
                && key_id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
            if !valid_id {
                panic!("GM_SIGNING_KEY_ID must be the key id from the server admin (e.g. gmk_1a2b3c4d).");
            }
            let raw = match decode_base64url(&secret) {
                Some(raw) if raw.len() == 32 => raw,
                _ => panic!("GM_SIGNING_SECRET must be the base64url secret from the server admin (32 bytes)."),
            };
            let mask = random_bytes(raw.len());
            let masked: Vec<u8> = raw.iter().zip(&mask).map(|(a, b)| a ^ b).collect();
            format!(
                "const SIGNING_KEY_ID: Option<&str> = Some({key_id:?});\n\
                 static SIGNING_KEY_A: [u8; {n}] = {masked:?};\n\
                 static SIGNING_KEY_B: [u8; {n}] = {mask:?};\n",
                n = raw.len()
            )
        }
        _ => panic!("Set both GM_SIGNING_KEY_ID and GM_SIGNING_SECRET, or neither."),
    };
    let out_dir = std::env::var("OUT_DIR").expect("OUT_DIR is set by cargo");
    let path = std::path::Path::new(&out_dir).join("signing_key.rs");
    std::fs::write(path, code).expect("write signing_key.rs");
}

/// Mask bytes from the randomly seeded std hasher (obfuscation only, not key material).
fn random_bytes(len: usize) -> Vec<u8> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut out = Vec::with_capacity(len + 8);
    let mut counter = 0_u64;
    while out.len() < len {
        let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
        hasher.write_u128(nanos);
        hasher.write_u64(counter);
        hasher.write_u32(std::process::id());
        out.extend_from_slice(&hasher.finish().to_le_bytes());
        counter += 1;
    }
    out.truncate(len);
    out
}

/// Base64url (RFC 4648 section 5), `=` padding optional.
fn decode_base64url(input: &str) -> Option<Vec<u8>> {
    let trimmed = input.trim_end_matches('=');
    let mut out = Vec::with_capacity(trimmed.len() * 3 / 4);
    let mut acc = 0_u32;
    let mut bits = 0_u32;
    for c in trimmed.bytes() {
        let value = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    (bits < 6).then_some(out)
}
