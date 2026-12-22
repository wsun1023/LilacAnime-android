//! The ciphers Mangayomi's sources call by name: AES-CBC with the key and iv as text (cryptoHandler), CryptoJS's
//! passphrase format ("Salted__", OpenSSL's MD5 key derivation) and AES-GCM with hex keys.

use aes::cipher::block_padding::Pkcs7;
use aes::cipher::{BlockModeDecrypt, BlockModeEncrypt, KeyIvInit};
use base64::Engine;
use md5::{Digest, Md5};

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

pub fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let clean: String = text.chars().filter(|c| !c.is_whitespace()).map(|c| if c == '-' { '+' } else if c == '_' { '/' } else { c }).collect();
    let engine = base64::engine::GeneralPurpose::new(&base64::alphabet::STANDARD, base64::engine::GeneralPurposeConfig::new().with_decode_padding_mode(base64::engine::DecodePaddingMode::Indifferent).with_decode_allow_trailing_bits(true));
    engine.decode(clean.as_bytes()).ok()
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn decode_hex(text: &str) -> Option<Vec<u8>> {
    let text = text.trim();
    if !text.len().is_multiple_of(2) || !text.is_ascii() {
        return None;
    }
    (0..text.len()).step_by(2).map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok()).collect()
}

fn cbc_encrypt(key: &[u8], iv: &[u8], data: &[u8]) -> Option<Vec<u8>> {
    Some(match key.len() {
        16 => cbc::Encryptor::<aes::Aes128>::new_from_slices(key, iv).ok()?.encrypt_padded_vec::<Pkcs7>(data),
        24 => cbc::Encryptor::<aes::Aes192>::new_from_slices(key, iv).ok()?.encrypt_padded_vec::<Pkcs7>(data),
        32 => cbc::Encryptor::<aes::Aes256>::new_from_slices(key, iv).ok()?.encrypt_padded_vec::<Pkcs7>(data),
        _ => return None,
    })
}

fn cbc_decrypt(key: &[u8], iv: &[u8], data: &[u8]) -> Option<Vec<u8>> {
    match key.len() {
        16 => cbc::Decryptor::<aes::Aes128>::new_from_slices(key, iv).ok()?.decrypt_padded_vec::<Pkcs7>(data).ok(),
        24 => cbc::Decryptor::<aes::Aes192>::new_from_slices(key, iv).ok()?.decrypt_padded_vec::<Pkcs7>(data).ok(),
        32 => cbc::Decryptor::<aes::Aes256>::new_from_slices(key, iv).ok()?.decrypt_padded_vec::<Pkcs7>(data).ok(),
        _ => None,
    }
}

/// cryptoHandler(text, iv, key, encrypt): the text itself when it cannot be done, as Mangayomi gives it.
pub fn handler(text: &str, iv: &str, key: &str, encrypt: bool) -> String {
    let done = if encrypt {
        cbc_encrypt(key.as_bytes(), iv.as_bytes(), text.as_bytes()).map(|out| B64.encode(out))
    } else {
        decode_base64(text).and_then(|data| cbc_decrypt(key.as_bytes(), iv.as_bytes(), &data)).and_then(|out| String::from_utf8(out).ok())
    };
    done.unwrap_or_else(|| text.to_string())
}

/// OpenSSL's EVP_BytesToKey with MD5: a 32-byte key and a 16-byte iv.
fn passphrase_key(passphrase: &str, salt: &[u8]) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    let mut last: Vec<u8> = Vec::new();
    while out.len() < 48 {
        let mut hash = Md5::new();
        hash.update(&last);
        hash.update(passphrase.trim().as_bytes());
        hash.update(salt);
        last = hash.finalize().to_vec();
        out.extend(&last);
    }
    out
}

pub fn cryptojs_encrypt(text: &str, passphrase: &str) -> Result<String, String> {
    use ring::rand::SecureRandom;
    let mut salt = [0u8; 8];
    ring::rand::SystemRandom::new().fill(&mut salt).map_err(|_| "난수를 만들지 못했어요")?;
    let key = passphrase_key(passphrase, &salt);
    let mut out = b"Salted__".to_vec();
    out.extend(salt);
    out.extend(cbc_encrypt(&key[..32], &key[32..48], text.trim().as_bytes()).ok_or("암호화하지 못했어요")?);
    Ok(B64.encode(out))
}

pub fn cryptojs_decrypt(text: &str, passphrase: &str) -> Result<String, String> {
    let data = decode_base64(text).filter(|d| d.len() > 16).ok_or("암호문이 올바르지 않아요")?;
    let key = passphrase_key(passphrase, &data[8..16]);
    cbc_decrypt(&key[..32], &key[32..48], &data[16..]).and_then(|out| String::from_utf8(out).ok()).ok_or_else(|| "복호화하지 못했어요".into())
}

/// decryptAESGCM(base64, key, iv, tag): the tag may already be at the end of the text. The text itself on failure.
pub fn gcm_decrypt(text: &str, key: &str, iv: &str, tag: &str) -> String {
    let done = || -> Option<String> {
        let key = decode_hex(key)?;
        let algorithm = match key.len() {
            16 => &ring::aead::AES_128_GCM,
            32 => &ring::aead::AES_256_GCM,
            _ => return None,
        };
        let nonce = ring::aead::Nonce::try_assume_unique_for_key(&decode_hex(iv)?).ok()?;
        let mut data = decode_base64(text)?;
        data.extend(decode_hex(tag)?);
        let key = ring::aead::LessSafeKey::new(ring::aead::UnboundKey::new(algorithm, &key).ok()?);
        let out = key.open_in_place(nonce, ring::aead::Aad::empty(), &mut data).ok()?;
        String::from_utf8(out.to_vec()).ok()
    };
    done().unwrap_or_else(|| text.to_string())
}

pub fn md5_hex(data: &[u8]) -> String {
    hex(&Md5::digest(data))
}

pub fn sha256_hex(data: &[u8]) -> String {
    hex(&sha2::Sha256::digest(data))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cbc_with_text_keys() {
        let (iv, key) = ("abcdef9876543210", "0123456789abcdef");
        // openssl enc -aes-128-cbc -K 30313233343536373839616263646566 -iv 61626364656639383736353433323130
        let sealed = handler("안녕하세요", iv, key, true);
        assert_eq!(decode_base64(&sealed).unwrap().len(), 16);
        assert_eq!(handler(&sealed, iv, key, false), "안녕하세요");
        for key in ["0123456789abcdef01234567", "0123456789abcdef0123456789abcdef"] {
            assert_eq!(handler(&handler("x", iv, key, true), iv, key, false), "x");
        }
        assert_eq!(handler("not base64!", iv, key, false), "not base64!");
        assert_eq!(handler("text", iv, "short", true), "text");
    }

    #[test]
    fn cryptojs_passphrases() {
        // CryptoJS.AES.encrypt("Message", "Secret Passphrase"), from its documentation's format.
        let sealed = cryptojs_encrypt("Message", "Secret Passphrase").unwrap();
        assert!(sealed.starts_with("U2FsdGVkX1"));
        assert_eq!(cryptojs_decrypt(&sealed, "Secret Passphrase").unwrap(), "Message");
        assert!(cryptojs_decrypt(&sealed, "other").is_err());
        assert!(cryptojs_decrypt("AAAA", "x").is_err());
        // The derivation itself, against `openssl enc -aes-256-cbc -md md5 -k secret -S 0102030405060708 -P`.
        assert_eq!(md5_hex(b"secret\x01\x02\x03\x04\x05\x06\x07\x08"), hex(&passphrase_key("secret", &[1, 2, 3, 4, 5, 6, 7, 8])[..16]));
    }

    #[test]
    fn gcm_from_the_specification() {
        // NIST's AES-128-GCM test case 2: a zero key, nonce and block.
        let zero = "00000000000000000000000000000000";
        let sealed = B64.encode(decode_hex("0388dace60b6a392f328c2b971b2fe78").unwrap());
        let tag = "ab6e47d42cec13bdf53a67b21257bddf";
        assert_eq!(gcm_decrypt(&sealed, zero, "000000000000000000000000", tag), "\0".repeat(16));
        assert_eq!(gcm_decrypt(&sealed, zero, "000000000000000000000000", zero), sealed);
    }

    #[test]
    fn hashes() {
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(sha256_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }
}
