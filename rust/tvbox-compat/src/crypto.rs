//! Bounded Rust AES/Base64/hash host operations replacing Java helper logic.
//! Inputs/outputs never appear in errors. CPU work checks task cancellation and
//! deadline between chunks; this module performs no networking or Java calls.

use crate::CancellationToken;
use aes::{Aes128, Aes192, Aes256};
use base64::{engine::general_purpose::STANDARD, Engine};
use cipher::{consts::U16, Block, BlockDecrypt, BlockEncrypt, BlockSizeUser, KeyInit};
use rand::{rngs::OsRng, RngCore};
use sha2::Digest;
use std::fmt;
use std::time::{Duration, Instant};

pub const MAX_CRYPTO_BYTES: usize = 4 * 1024 * 1024;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CryptoError {
    TooLarge,
    InvalidMode,
    InvalidKey,
    InvalidIv,
    InvalidLength,
    InvalidBase64,
    BadPadding,
    Entropy,
    Cancelled,
    Timeout,
}

impl fmt::Display for CryptoError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "crypto operation failed: {self:?}")
    }
}
impl std::error::Error for CryptoError {}

pub struct CryptoContext<'a> {
    token: &'a CancellationToken,
    deadline: Instant,
    extra_check: Option<&'a dyn Fn() -> bool>,
}
impl<'a> CryptoContext<'a> {
    pub fn new(token: &'a CancellationToken) -> Self {
        Self {
            token,
            deadline: Instant::now() + Duration::from_secs(5),
            extra_check: None,
        }
    }
    pub fn with_deadline(token: &'a CancellationToken, deadline: Instant) -> Self {
        Self {
            token,
            deadline,
            extra_check: None,
        }
    }
    pub fn with_validator(
        token: &'a CancellationToken,
        deadline: Instant,
        extra_check: &'a dyn Fn() -> bool,
    ) -> Self {
        Self {
            token,
            deadline,
            extra_check: Some(extra_check),
        }
    }
    pub fn check(&self) -> Result<(), CryptoError> {
        if self.token.is_cancelled() || self.extra_check.is_some_and(|check| !check()) {
            Err(CryptoError::Cancelled)
        } else if Instant::now() >= self.deadline {
            Err(CryptoError::Timeout)
        } else {
            Ok(())
        }
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Ecb,
    Cbc,
    Ctr,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Padding {
    None,
    Pkcs7,
}
fn mode(value: &str) -> Result<(Mode, Padding), CryptoError> {
    if value.len() > 64 {
        return Err(CryptoError::InvalidMode);
    }
    let value = value.to_ascii_uppercase();
    let mut parts = value.split('/');
    if parts.next() != Some("AES") {
        return Err(CryptoError::InvalidMode);
    }
    let mode = match parts.next() {
        Some("ECB") => Mode::Ecb,
        Some("CBC") => Mode::Cbc,
        Some("CTR") => Mode::Ctr,
        _ => return Err(CryptoError::InvalidMode),
    };
    let padding = match parts
        .next()
        .map(|part| part.strip_suffix("PADDING").unwrap_or(part))
    {
        Some("NO") => Padding::None,
        Some("PKCS5" | "PKCS7") => Padding::Pkcs7,
        _ => return Err(CryptoError::InvalidMode),
    };
    if parts.next().is_some() || mode == Mode::Ctr && padding != Padding::None {
        return Err(CryptoError::InvalidMode);
    }
    Ok((mode, padding))
}

/// Base64 accepts Android-style whitespace and URL-safe '-'/'_' input while
/// producing standard padded, unwrapped output.
pub fn decode_base64(input: &str, context: &CryptoContext<'_>) -> Result<Vec<u8>, CryptoError> {
    context.check()?;
    if input.len() > MAX_CRYPTO_BYTES {
        return Err(CryptoError::TooLarge);
    }
    let bytes: Vec<u8> = input
        .bytes()
        .filter(|byte| !byte.is_ascii_whitespace())
        .map(|byte| match byte {
            b'-' => b'+',
            b'_' => b'/',
            _ => byte,
        })
        .collect();
    // Android accepts unpadded final groups. Add only the missing terminal padding.
    let mut bytes = bytes;
    if bytes.len() % 4 == 1 {
        return Err(CryptoError::InvalidBase64);
    }
    while bytes.len() % 4 != 0 {
        bytes.push(b'=');
    }
    let result = STANDARD
        .decode(bytes)
        .map_err(|_| CryptoError::InvalidBase64)?;
    context.check()?;
    Ok(result)
}
pub fn encode_base64(input: &[u8], context: &CryptoContext<'_>) -> Result<String, CryptoError> {
    context.check()?;
    if input.len() > MAX_CRYPTO_BYTES + 16 {
        return Err(CryptoError::TooLarge);
    }
    let result = STANDARD.encode(input);
    context.check()?;
    Ok(result)
}

/// AES transformation with Java-compatible short key/IV zero-extension. Missing
/// CBC/CTR IV is randomly generated for encryption, rejected for decryption.
/// The helper intentionally does not weaken invalid key sizes or padding checks.
pub fn aes_bytes(
    transform: &str,
    encrypt: bool,
    input: &[u8],
    key: &[u8],
    iv: Option<&[u8]>,
    context: &CryptoContext<'_>,
) -> Result<Vec<u8>, CryptoError> {
    context.check()?;
    if input.len() > MAX_CRYPTO_BYTES {
        return Err(CryptoError::TooLarge);
    }
    let (mode, padding) = mode(transform)?;
    let key_len = key.len().max(16);
    if !matches!(key_len, 16 | 24 | 32) {
        return Err(CryptoError::InvalidKey);
    }
    let mut key_buffer = [0u8; 32];
    key_buffer[..key.len()].copy_from_slice(key);
    let mut iv_buffer = [0u8; 16];
    match (mode, iv) {
        (Mode::Ecb, Some(_)) => return Err(CryptoError::InvalidIv),
        (Mode::Ecb, None) => {}
        (_, Some(iv)) => {
            if iv.len() > 16 {
                return Err(CryptoError::InvalidIv);
            }
            iv_buffer[..iv.len()].copy_from_slice(iv);
        }
        (_, None) if encrypt => OsRng
            .try_fill_bytes(&mut iv_buffer)
            .map_err(|_| CryptoError::Entropy)?,
        (_, None) => return Err(CryptoError::InvalidIv),
    }
    match key_len {
        16 => run_aes::<Aes128>(
            mode,
            padding,
            encrypt,
            input,
            &key_buffer[..16],
            iv_buffer,
            context,
        ),
        24 => run_aes::<Aes192>(
            mode,
            padding,
            encrypt,
            input,
            &key_buffer[..24],
            iv_buffer,
            context,
        ),
        _ => run_aes::<Aes256>(
            mode,
            padding,
            encrypt,
            input,
            &key_buffer,
            iv_buffer,
            context,
        ),
    }
}
fn run_aes<C>(
    mode: Mode,
    padding: Padding,
    encrypt: bool,
    input: &[u8],
    key: &[u8],
    mut previous: [u8; 16],
    context: &CryptoContext<'_>,
) -> Result<Vec<u8>, CryptoError>
where
    C: BlockEncrypt + BlockDecrypt + KeyInit + BlockSizeUser<BlockSize = U16>,
{
    if mode != Mode::Ctr && (!encrypt || padding == Padding::None) && input.len() % 16 != 0 {
        return Err(CryptoError::InvalidLength);
    }
    if !encrypt && padding == Padding::Pkcs7 && input.is_empty() {
        return Err(CryptoError::BadPadding);
    }
    let cipher = C::new_from_slice(key).map_err(|_| CryptoError::InvalidKey)?;
    let pad = if encrypt && padding == Padding::Pkcs7 {
        16 - input.len() % 16
    } else {
        0
    };
    let mut output = Vec::with_capacity(input.len() + pad);
    output.extend_from_slice(input);
    output.resize(input.len() + pad, pad as u8);
    for (index, bytes) in output.chunks_mut(16).enumerate() {
        if index % 1024 == 0 {
            context.check()?;
        }
        let mut block = Block::<C>::default();
        if mode == Mode::Ctr {
            block.copy_from_slice(&previous);
            cipher.encrypt_block(&mut block);
            for (target, mask) in bytes.iter_mut().zip(block.iter()) {
                *target ^= mask;
            }
            for byte in previous.iter_mut().rev() {
                *byte = byte.wrapping_add(1);
                if *byte != 0 {
                    break;
                }
            }
        } else {
            block.copy_from_slice(bytes);
            if encrypt {
                if mode == Mode::Cbc {
                    for (byte, mask) in block.iter_mut().zip(previous.iter()) {
                        *byte ^= mask;
                    }
                }
                cipher.encrypt_block(&mut block);
                if mode == Mode::Cbc {
                    previous.copy_from_slice(&block);
                }
            } else {
                let mut ciphertext = [0; 16];
                ciphertext.copy_from_slice(&block);
                cipher.decrypt_block(&mut block);
                if mode == Mode::Cbc {
                    for (byte, mask) in block.iter_mut().zip(previous.iter()) {
                        *byte ^= mask;
                    }
                    previous = ciphertext;
                }
            }
            bytes.copy_from_slice(&block);
        }
    }
    if !encrypt && padding == Padding::Pkcs7 {
        let pad = usize::from(*output.last().ok_or(CryptoError::BadPadding)?);
        if pad == 0 || pad > 16 || pad > output.len() {
            return Err(CryptoError::BadPadding);
        }
        let mut mismatch = 0;
        for &byte in &output[output.len() - pad..] {
            mismatch |= byte ^ pad as u8;
        }
        if mismatch != 0 {
            return Err(CryptoError::BadPadding);
        }
        output.truncate(output.len() - pad);
    }
    context.check()?;
    Ok(output)
}
pub fn aes_text(
    transform: &str,
    encrypt: bool,
    input: &str,
    in_base64: bool,
    key: &str,
    iv: Option<&str>,
    out_base64: bool,
    context: &CryptoContext<'_>,
) -> Result<String, CryptoError> {
    let decoded;
    let input = if in_base64 {
        decoded = decode_base64(input, context)?;
        decoded.as_slice()
    } else {
        input.as_bytes()
    };
    let output = aes_bytes(
        transform,
        encrypt,
        input,
        key.as_bytes(),
        iv.map(str::as_bytes),
        context,
    )?;
    let result = if out_base64 {
        encode_base64(&output, context)?
    } else {
        String::from_utf8_lossy(&output).into_owned()
    };
    context.check()?;
    Ok(result)
}

#[derive(Clone, Copy)]
pub enum Hash {
    Md5,
    Sha1,
    Sha256,
}
pub fn hash_hex(
    algorithm: Hash,
    input: &[u8],
    context: &CryptoContext<'_>,
) -> Result<String, CryptoError> {
    if input.len() > MAX_CRYPTO_BYTES {
        return Err(CryptoError::TooLarge);
    }
    fn digest<D: Digest + Default>(
        input: &[u8],
        context: &CryptoContext<'_>,
    ) -> Result<String, CryptoError> {
        let mut digest = D::default();
        for chunk in input.chunks(16 * 1024) {
            context.check()?;
            digest.update(chunk);
        }
        let bytes = digest.finalize();
        let mut hex = String::with_capacity(bytes.len() * 2);
        for byte in bytes {
            use std::fmt::Write;
            write!(hex, "{byte:02x}").unwrap();
        }
        context.check()?;
        Ok(hex)
    }
    match algorithm {
        Hash::Md5 => digest::<md5::Md5>(input, context),
        Hash::Sha1 => digest::<sha1::Sha1>(input, context),
        Hash::Sha256 => digest::<sha2::Sha256>(input, context),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn aes_cbc_and_ctr_match_nist_vectors() {
        let token = CancellationToken::new();
        let context = CryptoContext::new(&token);
        let key = [
            0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6, 0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf,
            0x4f, 0x3c,
        ];
        let input = [
            0x6b, 0xc1, 0xbe, 0xe2, 0x2e, 0x40, 0x9f, 0x96, 0xe9, 0x3d, 0x7e, 0x11, 0x73, 0x93,
            0x17, 0x2a,
        ];
        let iv = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
        let expected = [
            0x76, 0x49, 0xab, 0xac, 0x81, 0x19, 0xb2, 0x46, 0xce, 0xe9, 0x8e, 0x9b, 0x12, 0xe9,
            0x19, 0x7d,
        ];
        assert_eq!(
            aes_bytes("AES/CBC/NoPadding", true, &input, &key, Some(&iv), &context).unwrap(),
            expected
        );
        assert_eq!(
            aes_bytes(
                "AES/CBC/NoPadding",
                false,
                &expected,
                &key,
                Some(&iv),
                &context
            )
            .unwrap(),
            input
        );
        let counter = [
            0xf0, 0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9, 0xfa, 0xfb, 0xfc, 0xfd,
            0xfe, 0xff,
        ];
        let expected = [
            0x87, 0x4d, 0x61, 0x91, 0xb6, 0x20, 0xe3, 0x26, 0x1b, 0xef, 0x68, 0x64, 0x99, 0x0d,
            0xb6, 0xce,
        ];
        assert_eq!(
            aes_bytes(
                "AES/CTR/NoPadding",
                true,
                &input,
                &key,
                Some(&counter),
                &context
            )
            .unwrap(),
            expected
        );
    }
    #[test]
    fn padding_short_keys_base64_and_hashes_match_helpers() {
        let token = CancellationToken::new();
        let context = CryptoContext::new(&token);
        let encrypted = aes_text(
            "AES/CBC/PKCS5",
            true,
            "hello 世界",
            false,
            "short",
            Some("iv"),
            true,
            &context,
        )
        .unwrap();
        assert_eq!(
            aes_text(
                "AES/CBC/PKCS5",
                false,
                &encrypted,
                true,
                "short",
                Some("iv"),
                false,
                &context
            )
            .unwrap(),
            "hello 世界"
        );
        assert_eq!(decode_base64("_w\n", &context).unwrap(), vec![255]);
        assert_eq!(
            hash_hex(Hash::Md5, b"abc", &context).unwrap(),
            "900150983cd24fb0d6963f7d28e17f72"
        );
        assert_eq!(
            hash_hex(Hash::Sha1, b"abc", &context).unwrap(),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        assert_eq!(
            hash_hex(Hash::Sha256, b"abc", &context).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
    #[test]
    fn rejects_bad_padding_bounds_and_cancelled_work() {
        let token = CancellationToken::new();
        let context = CryptoContext::new(&token);
        let encrypted = aes_bytes(
            "AES/ECB/NoPadding",
            true,
            &[0; 16],
            &[0; 16],
            None,
            &context,
        )
        .unwrap();
        assert_eq!(
            aes_bytes("AES/ECB/PKCS5", false, &encrypted, &[0; 16], None, &context),
            Err(CryptoError::BadPadding)
        );
        assert_eq!(
            aes_bytes(
                "AES/CBC/NoPadding",
                true,
                &[0; 3],
                &[0; 16],
                Some(&[0; 16]),
                &context
            ),
            Err(CryptoError::InvalidLength)
        );
        token.cancel();
        assert_eq!(
            hash_hex(Hash::Sha256, b"abc", &context),
            Err(CryptoError::Cancelled)
        );
    }
}
