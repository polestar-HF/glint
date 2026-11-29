//! Local secret encryption for `config.json` API keys using Windows DPAPI.
//!
//! Secrets (`EngineConfig::api_key` and `EngineConfig::api_secret`) are encrypted on save
//! with `CryptProtectData` (CurrentUser scope, non-interactive `CRYPTPROTECT_UI_FORBIDDEN`)
//! and stored as `"dpapi:<base64>"`. On load, `"dpapi:"` values are decrypted back into
//! memory; legacy plaintext values from older configs are accepted seamlessly and migrated
//! on the next save (and automatically on first load on Windows).

use crate::config::Config;

const DPAPI_PREFIX: &str = "dpapi:";
#[cfg(windows)]
const ENTROPY: &[u8] = b"Glint.ApiSecret.v1";

/// Result of inspecting and decrypting one stored secret field.
#[derive(Debug, PartialEq, Eq)]
pub enum UnprotectOutcome {
    /// Already encrypted with DPAPI and decrypted cleanly.
    Decrypted(String),
    /// Stored in legacy plaintext (no `dpapi:` prefix); should be migrated on save.
    Plaintext,
    /// Had `dpapi:` prefix but could not be decrypted (e.g. config moved from another PC/user).
    Corrupted,
}

/// Summary of secrets processed during [`decrypt_config`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DecryptStats {
    pub migrated_plaintext: usize,
    pub unreadable: usize,
}

/// Returns a copy of `cfg` with all non-empty engine secrets protected for disk persistence.
pub fn encrypt_config(cfg: &Config) -> Config {
    let mut out = cfg.clone();
    for engine in &mut out.translate.engines {
        encrypt_opt(&mut engine.api_key, &engine.id, "apiKey");
        encrypt_opt(&mut engine.api_secret, &engine.id, "apiSecret");
    }
    out
}

/// Decrypts all engine secrets in `cfg` in place. Unreadable DPAPI blobs are cleared to
/// `None` so ciphertext is never sent to a remote API or double-encrypted on the next save.
pub fn decrypt_config(cfg: &mut Config) -> DecryptStats {
    let mut stats = DecryptStats::default();
    for engine in &mut cfg.translate.engines {
        decrypt_opt(&mut engine.api_key, &engine.id, "apiKey", &mut stats);
        decrypt_opt(&mut engine.api_secret, &engine.id, "apiSecret", &mut stats);
    }
    stats
}

fn encrypt_opt(slot: &mut Option<String>, engine_id: &str, field: &str) {
    let Some(value) = slot.as_deref() else {
        return;
    };
    if value.trim().is_empty() || value.starts_with(DPAPI_PREFIX) {
        return;
    }
    match protect_string(value) {
        Ok(protected) => *slot = Some(protected),
        Err(e) => {
            log::warn!("failed to encrypt {engine_id}.{field} with DPAPI: {e}");
        }
    }
}

fn decrypt_opt(slot: &mut Option<String>, engine_id: &str, field: &str, stats: &mut DecryptStats) {
    let Some(raw) = slot.as_deref() else {
        return;
    };
    if raw.trim().is_empty() {
        return;
    }
    match unprotect_string(raw) {
        UnprotectOutcome::Decrypted(plain) => *slot = Some(plain),
        UnprotectOutcome::Plaintext => {
            stats.migrated_plaintext += 1;
        }
        UnprotectOutcome::Corrupted => {
            log::warn!(
                "could not decrypt {engine_id}.{field} (config may have been copied from another Windows user or PC); clearing secret"
            );
            *slot = None;
            stats.unreadable += 1;
        }
    }
}

pub fn protect_string(plain: &str) -> Result<String, String> {
    #[cfg(windows)]
    {
        let blob = win_dpapi::protect(plain.as_bytes())?;
        Ok(format!("{DPAPI_PREFIX}{}", b64_encode(&blob)))
    }
    #[cfg(not(windows))]
    {
        Ok(plain.to_string())
    }
}

pub fn unprotect_string(stored: &str) -> UnprotectOutcome {
    let Some(encoded) = stored.strip_prefix(DPAPI_PREFIX) else {
        return UnprotectOutcome::Plaintext;
    };
    let Ok(bytes) = b64_decode(encoded) else {
        return UnprotectOutcome::Corrupted;
    };
    #[cfg(windows)]
    {
        match win_dpapi::unprotect(&bytes) {
            Ok(plain_bytes) => match String::from_utf8(plain_bytes) {
                Ok(s) => UnprotectOutcome::Decrypted(s),
                Err(_) => UnprotectOutcome::Corrupted,
            },
            Err(_) => UnprotectOutcome::Corrupted,
        }
    }
    #[cfg(not(windows))]
    {
        let _ = bytes;
        UnprotectOutcome::Corrupted
    }
}

#[cfg(windows)]
mod win_dpapi {
    use std::ptr::null_mut;

    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    use super::ENTROPY;

    pub(super) fn protect(plain: &[u8]) -> Result<Vec<u8>, String> {
        let input = CRYPT_INTEGER_BLOB {
            cbData: u32::try_from(plain.len()).map_err(|_| "secret too large".to_string())?,
            pbData: plain.as_ptr().cast_mut(),
        };
        let entropy = CRYPT_INTEGER_BLOB {
            cbData: ENTROPY.len() as u32,
            pbData: ENTROPY.as_ptr().cast_mut(),
        };
        let mut output = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: null_mut(),
        };
        // SAFETY: `input` and `entropy` point to valid byte slices for the duration of the call;
        // `CryptProtectData` allocates `output.pbData` via LocalAlloc and we free it below.
        unsafe {
            CryptProtectData(
                &input,
                PCWSTR::null(),
                Some(&entropy),
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
            .map_err(|e| format!("CryptProtectData: {e}"))?;
            let bytes = if output.pbData.is_null() || output.cbData == 0 {
                Vec::new()
            } else {
                std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec()
            };
            if !output.pbData.is_null() {
                let _ = LocalFree(Some(HLOCAL(output.pbData.cast())));
            }
            Ok(bytes)
        }
    }

    pub(super) fn unprotect(cipher: &[u8]) -> Result<Vec<u8>, String> {
        let input = CRYPT_INTEGER_BLOB {
            cbData: u32::try_from(cipher.len()).map_err(|_| "ciphertext too large".to_string())?,
            pbData: cipher.as_ptr().cast_mut(),
        };
        let entropy = CRYPT_INTEGER_BLOB {
            cbData: ENTROPY.len() as u32,
            pbData: ENTROPY.as_ptr().cast_mut(),
        };
        let mut output = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: null_mut(),
        };
        // SAFETY: `input` and `entropy` point to valid byte slices; `output.pbData` is freed via
        // LocalFree before returning.
        unsafe {
            CryptUnprotectData(
                &input,
                None,
                Some(&entropy),
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
            .map_err(|e| format!("CryptUnprotectData: {e}"))?;
            let bytes = if output.pbData.is_null() || output.cbData == 0 {
                Vec::new()
            } else {
                std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec()
            };
            if !output.pbData.is_null() {
                let _ = LocalFree(Some(HLOCAL(output.pbData.cast())));
            }
            Ok(bytes)
        }
    }
}

// ── Minimal RFC 4648 standard Base64 (avoids adding an external crate) ────────

const B64_TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn b64_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let (chunks, rem) = input.as_chunks::<3>();
    for &[a, b, c] in chunks {
        let n = ((a as u32) << 16) | ((b as u32) << 8) | (c as u32);
        out.push(B64_TABLE[((n >> 18) & 63) as usize] as char);
        out.push(B64_TABLE[((n >> 12) & 63) as usize] as char);
        out.push(B64_TABLE[((n >> 6) & 63) as usize] as char);
        out.push(B64_TABLE[(n & 63) as usize] as char);
    }
    match rem {
        [a] => {
            let n = (*a as u32) << 16;
            out.push(B64_TABLE[((n >> 18) & 63) as usize] as char);
            out.push(B64_TABLE[((n >> 12) & 63) as usize] as char);
            out.push('=');
            out.push('=');
        }
        [a, b] => {
            let n = ((*a as u32) << 16) | ((*b as u32) << 8);
            out.push(B64_TABLE[((n >> 18) & 63) as usize] as char);
            out.push(B64_TABLE[((n >> 12) & 63) as usize] as char);
            out.push(B64_TABLE[((n >> 6) & 63) as usize] as char);
            out.push('=');
        }
        _ => {}
    }
    out
}

pub(crate) fn b64_decode(input: &str) -> Result<Vec<u8>, ()> {
    let bytes = input.as_bytes();
    if !bytes.len().is_multiple_of(4) {
        return Err(());
    }
    let mut out = Vec::with_capacity((bytes.len() / 4) * 3);
    let (quads, _) = bytes.as_chunks::<4>();
    for (idx, &[a, b, c, d]) in quads.iter().enumerate() {
        let is_last = idx + 1 == quads.len();
        let va = decode_val(a)?;
        let vb = decode_val(b)?;
        match (c, d) {
            (b'=', b'=') if is_last => {
                out.push((va << 2) | (vb >> 4));
            }
            (c_byte, b'=') if is_last => {
                let vc = decode_val(c_byte)?;
                out.push((va << 2) | (vb >> 4));
                out.push((vb << 4) | (vc >> 2));
            }
            (c_byte, d_byte) => {
                let vc = decode_val(c_byte)?;
                let vd = decode_val(d_byte)?;
                out.push((va << 2) | (vb >> 4));
                out.push((vb << 4) | (vc >> 2));
                out.push((vc << 6) | vd);
            }
        }
    }
    Ok(out)
}

fn decode_val(b: u8) -> Result<u8, ()> {
    match b {
        b'A'..=b'Z' => Ok(b - b'A'),
        b'a'..=b'z' => Ok(b - b'a' + 26),
        b'0'..=b'9' => Ok(b - b'0' + 52),
        b'+' => Ok(62),
        b'/' => Ok(63),
        _ => Err(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_round_trips_all_padding_cases() {
        for sample in [
            b"".as_slice(),
            b"f",
            b"fo",
            b"foo",
            b"foob",
            b"fooba",
            b"foobar",
            &[0u8, 1, 2, 127, 128, 254, 255],
        ] {
            let enc = b64_encode(sample);
            assert_eq!(b64_decode(&enc).unwrap(), sample);
        }
        assert!(b64_decode("abc").is_err());
        assert!(b64_decode("ab$d").is_err());
    }

    #[test]
    fn plaintext_and_corrupted_dpapi_are_classified() {
        assert_eq!(
            unprotect_string("sk-plain-key"),
            UnprotectOutcome::Plaintext
        );
        assert_eq!(
            unprotect_string("dpapi:!!!not-base64!!!"),
            UnprotectOutcome::Corrupted
        );
    }

    #[cfg(windows)]
    #[test]
    fn dpapi_round_trips_config_secrets() {
        let mut cfg = Config::default();
        cfg.translate.engines[0].api_key = Some("sk-secret-12345".into());
        cfg.translate.engines[0].api_secret = Some("secret-token".into());

        let protected = encrypt_config(&cfg);
        let key_disk = protected.translate.engines[0].api_key.as_deref().unwrap();
        let sec_disk = protected.translate.engines[0]
            .api_secret
            .as_deref()
            .unwrap();
        assert!(key_disk.starts_with(DPAPI_PREFIX));
        assert!(sec_disk.starts_with(DPAPI_PREFIX));
        assert!(!key_disk.contains("sk-secret-12345"));

        let mut restored = protected;
        let stats = decrypt_config(&mut restored);
        assert_eq!(stats, DecryptStats::default());
        assert_eq!(
            restored.translate.engines[0].api_key.as_deref(),
            Some("sk-secret-12345")
        );
        assert_eq!(
            restored.translate.engines[0].api_secret.as_deref(),
            Some("secret-token")
        );
    }
}
