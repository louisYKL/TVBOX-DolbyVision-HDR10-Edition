//! Bounded PKCS#1 v1.5 RSA host operations matching Java Cipher's four
//! public/private encrypt/decrypt directions. Keys and plaintext are never logged.
//! Native RSA input is kept separate from the TLS client's certificate handling.

use crate::crypto::{decode_base64, CryptoContext, CryptoError, MAX_CRYPTO_BYTES};
use base64::{engine::general_purpose::STANDARD, Engine};
use rand::{
    rngs::{OsRng, StdRng},
    RngCore, SeedableRng,
};
use rsa::pkcs1::{DecodeRsaPrivateKey, DecodeRsaPublicKey};
use rsa::pkcs8::{DecodePrivateKey, DecodePublicKey};
use rsa::traits::PublicKeyParts;
use rsa::{BigUint, Pkcs1v15Encrypt, Pkcs1v15Sign, RsaPrivateKey, RsaPublicKey};

pub const MAX_RSA_KEY_BYTES: usize = 32 * 1024;
pub const MAX_RSA_BITS: usize = 4096;
pub const MAX_RSA_OUTPUT_BYTES: usize = 8 * 1024 * 1024;

fn check_key(key: &impl PublicKeyParts) -> Result<(), CryptoError> {
    if key.n().bits() < 512 || key.n().bits() > MAX_RSA_BITS || key.e().bits() > 64 {
        return Err(CryptoError::InvalidKey);
    }
    Ok(())
}
fn public_key(key: &str, context: &CryptoContext<'_>) -> Result<RsaPublicKey, CryptoError> {
    if key.len() > MAX_RSA_KEY_BYTES {
        return Err(CryptoError::TooLarge);
    }
    let key = key.trim();
    let key = if key.starts_with("-----BEGIN") {
        RsaPublicKey::from_public_key_pem(key)
            .or_else(|_| RsaPublicKey::from_pkcs1_pem(key))
            .map_err(|_| CryptoError::InvalidKey)?
    } else {
        let bytes = decode_base64(key, context)?;
        RsaPublicKey::from_public_key_der(&bytes)
            .or_else(|_| RsaPublicKey::from_pkcs1_der(&bytes))
            .map_err(|_| CryptoError::InvalidKey)?
    };
    check_key(&key)?;
    context.check()?;
    Ok(key)
}
fn private_key(key: &str, context: &CryptoContext<'_>) -> Result<RsaPrivateKey, CryptoError> {
    if key.len() > MAX_RSA_KEY_BYTES {
        return Err(CryptoError::TooLarge);
    }
    let key = key.trim();
    let key = if key.starts_with("-----BEGIN") {
        RsaPrivateKey::from_pkcs8_pem(key)
            .or_else(|_| RsaPrivateKey::from_pkcs1_pem(key))
            .map_err(|_| CryptoError::InvalidKey)?
    } else {
        let bytes = decode_base64(key, context)?;
        RsaPrivateKey::from_pkcs8_der(&bytes)
            .or_else(|_| RsaPrivateKey::from_pkcs1_der(&bytes))
            .map_err(|_| CryptoError::InvalidKey)?
    };
    check_key(&key)?;
    key.validate().map_err(|_| CryptoError::InvalidKey)?;
    context.check()?;
    Ok(key)
}
fn rng() -> Result<StdRng, CryptoError> {
    // Seed once through the fallible OS API; subsequent RSA padding/blinding
    // operations cannot panic because the OS entropy source became unavailable.
    let mut seed = [0u8; 32];
    OsRng
        .try_fill_bytes(&mut seed)
        .map_err(|_| CryptoError::Entropy)?;
    Ok(StdRng::from_seed(seed))
}
fn recover_public(key: &RsaPublicKey, cipher: &[u8]) -> Result<Vec<u8>, CryptoError> {
    if cipher.len() != key.size() {
        return Err(CryptoError::InvalidLength);
    }
    let cipher = BigUint::from_bytes_be(cipher);
    if &cipher >= key.n() {
        return Err(CryptoError::BadPadding);
    }
    let raw = cipher.modpow(key.e(), key.n()).to_bytes_be();
    let mut encoded = vec![0; key.size()];
    if raw.len() > encoded.len() {
        return Err(CryptoError::BadPadding);
    }
    let start = encoded.len() - raw.len();
    encoded[start..].copy_from_slice(&raw);
    if encoded.get(..2) != Some(&[0, 1][..]) {
        return Err(CryptoError::BadPadding);
    }
    let end = encoded[2..]
        .iter()
        .position(|byte| *byte == 0)
        .map(|index| index + 2)
        .ok_or(CryptoError::BadPadding)?;
    if end < 10 || encoded[2..end].iter().any(|byte| *byte != 0xff) {
        return Err(CryptoError::BadPadding);
    }
    Ok(encoded[end + 1..].to_vec())
}

/// Java `Crypto.rsa` always uses PKCS#1 padding and segments by modulus size.
/// `segmented=false` matches the default `rsaEncrypt`/`rsaDecrypt` helpers.
/// An explicit encryption chunk size supports their legacy `block=false` (117).
pub fn rsa_bytes(
    public: bool,
    encrypt: bool,
    input: &[u8],
    key: &str,
    segmented: bool,
    explicit_chunk: Option<usize>,
    context: &CryptoContext<'_>,
) -> Result<Vec<u8>, CryptoError> {
    context.check()?;
    if input.len() > MAX_CRYPTO_BYTES {
        return Err(CryptoError::TooLarge);
    }
    let (public_key, private_key, size) = if public {
        let key = self::public_key(key, context)?;
        let size = key.size();
        (Some(key), None, size)
    } else {
        let key = self::private_key(key, context)?;
        let size = key.size();
        (None, Some(key), size)
    };
    let max_plain = size.checked_sub(11).ok_or(CryptoError::InvalidKey)?;
    let chunk_size = if encrypt {
        explicit_chunk.unwrap_or(max_plain)
    } else {
        size
    };
    if chunk_size == 0 || encrypt && chunk_size > max_plain {
        return Err(CryptoError::InvalidLength);
    }
    if !segmented && input.len() > chunk_size || !encrypt && input.len() % size != 0 {
        return Err(CryptoError::InvalidLength);
    }
    if input.is_empty() && segmented {
        return Ok(Vec::new());
    }
    let count = if input.is_empty() {
        1
    } else {
        input.len() / chunk_size + usize::from(input.len() % chunk_size != 0)
    };
    let maximum = count.checked_mul(size).ok_or(CryptoError::TooLarge)?;
    if maximum > MAX_RSA_OUTPUT_BYTES {
        return Err(CryptoError::TooLarge);
    }
    let mut rng = rng()?;
    let mut output = Vec::with_capacity(maximum);
    let mut process = |chunk: &[u8]| -> Result<(), CryptoError> {
        context.check()?;
        let data = match (public, encrypt) {
            (true, true) => public_key
                .as_ref()
                .ok_or(CryptoError::InvalidKey)?
                .encrypt(&mut rng, Pkcs1v15Encrypt, chunk)
                .map_err(|_| CryptoError::BadPadding)?,
            (true, false) => {
                recover_public(public_key.as_ref().ok_or(CryptoError::InvalidKey)?, chunk)?
            }
            (false, true) => private_key
                .as_ref()
                .ok_or(CryptoError::InvalidKey)?
                .sign_with_rng(&mut rng, Pkcs1v15Sign::new_unprefixed(), chunk)
                .map_err(|_| CryptoError::BadPadding)?,
            (false, false) => private_key
                .as_ref()
                .ok_or(CryptoError::InvalidKey)?
                .decrypt_blinded(&mut rng, Pkcs1v15Encrypt, chunk)
                .map_err(|_| CryptoError::BadPadding)?,
        };
        output.extend_from_slice(&data);
        context.check()?;
        Ok(())
    };
    if input.is_empty() {
        process(&[])?;
    } else {
        for chunk in input.chunks(chunk_size) {
            process(chunk)?;
        }
    }
    Ok(output)
}
pub fn rsa_text(
    public: bool,
    encrypt: bool,
    input: &str,
    in_base64: bool,
    key: &str,
    out_base64: bool,
    segmented: bool,
    explicit_chunk: Option<usize>,
    context: &CryptoContext<'_>,
) -> Result<String, CryptoError> {
    let decoded;
    let input = if in_base64 {
        decoded = decode_base64(input, context)?;
        decoded.as_slice()
    } else {
        input.as_bytes()
    };
    let output = rsa_bytes(
        public,
        encrypt,
        input,
        key,
        segmented,
        explicit_chunk,
        context,
    )?;
    let result = if out_base64 {
        STANDARD.encode(output)
    } else {
        String::from_utf8_lossy(&output).into_owned()
    };
    context.check()?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CancellationToken;
    use rsa::pkcs8::{EncodePrivateKey, EncodePublicKey, LineEnding};
    #[test]
    fn java_directions_and_segmented_messages_round_trip() {
        let token = CancellationToken::new();
        let context = CryptoContext::new(&token);
        let mut random = StdRng::from_seed([42; 32]);
        let private = RsaPrivateKey::new(&mut random, 1024).unwrap();
        let public = private
            .to_public_key()
            .to_public_key_pem(LineEnding::LF)
            .unwrap();
        let private = private.to_pkcs8_pem(LineEnding::LF).unwrap();
        let input = b"a native Rust crawler message";
        let ciphertext = rsa_bytes(true, true, input, &public, true, None, &context).unwrap();
        assert_eq!(
            rsa_bytes(false, false, &ciphertext, &private, true, None, &context).unwrap(),
            input
        );
        let signature = rsa_bytes(false, true, input, &private, true, None, &context).unwrap();
        assert_eq!(
            rsa_bytes(true, false, &signature, &public, true, None, &context).unwrap(),
            input
        );
        let long = vec![b'x'; 400];
        let cipher = rsa_bytes(true, true, &long, &public, true, None, &context).unwrap();
        assert_eq!(
            rsa_bytes(false, false, &cipher, &private, true, None, &context).unwrap(),
            long
        );
        assert_eq!(
            rsa_bytes(true, true, &long, &public, false, None, &context),
            Err(CryptoError::InvalidLength)
        );
    }
}
