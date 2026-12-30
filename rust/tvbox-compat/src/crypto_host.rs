//! Concrete Rust crypto adapter for the QuickJS host interface. Network, DOM,
//! proxy and storage capabilities are delegated to the supplied application host.

use crate::crypto::{self, CryptoContext, CryptoError, Hash};
use crate::quickjs::{QuickJsHost, QuickJsHostContext, QuickJsHostError};
use serde_json::Value;

pub struct CryptoHost<H> {
    inner: H,
}
impl<H> CryptoHost<H> {
    pub fn new(inner: H) -> Self {
        Self { inner }
    }
}
fn invalid() -> QuickJsHostError {
    QuickJsHostError::Failed("invalid crypto arguments".into())
}
fn string(args: &[Value], index: usize) -> Result<&str, QuickJsHostError> {
    args.get(index).and_then(Value::as_str).ok_or_else(invalid)
}
fn boolean(args: &[Value], index: usize) -> Result<bool, QuickJsHostError> {
    args.get(index).and_then(Value::as_bool).ok_or_else(invalid)
}
fn error(error: CryptoError) -> QuickJsHostError {
    match error {
        CryptoError::Cancelled => QuickJsHostError::Cancelled,
        CryptoError::Timeout => QuickJsHostError::Timeout,
        _ => QuickJsHostError::Failed(error.to_string()),
    }
}
impl<H: QuickJsHost> QuickJsHost for CryptoHost<H> {
    fn module_source(
        &self,
        context: &QuickJsHostContext,
        url: &str,
    ) -> Result<String, QuickJsHostError> {
        self.inner.module_source(context, url)
    }
    fn req(
        &self,
        context: &QuickJsHostContext,
        url: &str,
        options: &Value,
    ) -> Result<Value, QuickJsHostError> {
        self.inner.req(context, url, options)
    }
    fn crypto(
        &self,
        context: &QuickJsHostContext,
        operation: &str,
        args: &[Value],
    ) -> Result<Value, QuickJsHostError> {
        context.check()?;
        let _permit = crate::resources::CpuGovernor::global()
            .acquire_checked(context.deadline, || context.check().is_err())
            .map_err(|error| match error {
                crate::resources::AdmissionError::Cancelled => QuickJsHostError::Cancelled,
                _ => QuickJsHostError::Timeout,
            })?;
        let check = || context.check().is_ok();
        let control =
            CryptoContext::with_validator(&context.cancellation, context.deadline, &check);
        let result = match operation {
            "aesX" => {
                if args.len() != 7 {
                    return Err(invalid());
                }
                let iv = match &args[5] {
                    Value::Null => None,
                    Value::String(iv) => Some(iv.as_str()),
                    _ => return Err(invalid()),
                };
                crypto::aes_text(
                    string(args, 0)?,
                    boolean(args, 1)?,
                    string(args, 2)?,
                    boolean(args, 3)?,
                    string(args, 4)?,
                    iv,
                    boolean(args, 6)?,
                    &control,
                )
            }
            "rsaX" => {
                if args.len() != 7 {
                    return Err(invalid());
                }
                let _legacy_mode = string(args, 0)?; // Java Crypto.rsa always uses PKCS#1.
                crate::rsa_host::rsa_text(
                    boolean(args, 1)?,
                    boolean(args, 2)?,
                    string(args, 3)?,
                    boolean(args, 4)?,
                    string(args, 5)?,
                    boolean(args, 6)?,
                    true,
                    None,
                    &control,
                )
            }
            "rsaEncrypt" | "rsaDecrypt" => {
                if !(2..=3).contains(&args.len()) {
                    return Err(invalid());
                }
                let options = args.get(2).unwrap_or(&Value::Null);
                if !options.is_null() && !options.is_object() {
                    return Err(invalid());
                }
                if options
                    .get("config")
                    .and_then(Value::as_str)
                    .is_some_and(|config| !config.eq_ignore_ascii_case("RSA/ECB/PKCS1Padding"))
                {
                    return self.inner.crypto(context, operation, args);
                }
                let kind = options.get("type").and_then(Value::as_i64).unwrap_or(1);
                let long = options.get("long").and_then(Value::as_i64).unwrap_or(1);
                if !(1..=2).contains(&kind) || !(1..=2).contains(&long) {
                    return Err(invalid());
                }
                let encrypt = operation == "rsaEncrypt";
                let public = if encrypt { kind == 1 } else { kind == 2 };
                let fixed = encrypt
                    && long == 2
                    && options.get("block").and_then(Value::as_bool) == Some(false);
                crate::rsa_host::rsa_text(
                    public,
                    encrypt,
                    string(args, 0)?,
                    !encrypt,
                    string(args, 1)?,
                    encrypt,
                    long == 2,
                    fixed.then_some(117),
                    &control,
                )
            }
            "md5" | "sha1" | "sha256" => {
                if args.len() != 1 {
                    return Err(invalid());
                }
                let algorithm = match operation {
                    "md5" => Hash::Md5,
                    "sha1" => Hash::Sha1,
                    _ => Hash::Sha256,
                };
                crypto::hash_hex(algorithm, string(args, 0)?.as_bytes(), &control)
            }
            "base64Encode" => crypto::encode_base64(string(args, 0)?.as_bytes(), &control),
            "base64Decode" => crypto::decode_base64(string(args, 0)?, &control)
                .map(|bytes| String::from_utf8_lossy(&bytes).into_owned()),
            _ => return self.inner.crypto(context, operation, args),
        };
        context.check()?;
        result.map(Value::String).map_err(error)
    }
    fn parse(
        &self,
        context: &QuickJsHostContext,
        operation: &str,
        args: &[Value],
    ) -> Result<Value, QuickJsHostError> {
        self.inner.parse(context, operation, args)
    }
    fn other(
        &self,
        context: &QuickJsHostContext,
        operation: &str,
        args: &[Value],
    ) -> Result<Value, QuickJsHostError> {
        self.inner.other(context, operation, args)
    }
    fn log(&self, context: &QuickJsHostContext, level: &str, args: &[Value]) {
        self.inner.log(context, level, args);
    }
}
