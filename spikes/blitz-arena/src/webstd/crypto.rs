//! Web Crypto ciphers for webstd/crypto.js (ops 1220..=1229) via `ring`, which rustls already
//! links. Key material stays in the page's JS heap (the CryptoKey's internal slot, so it
//! hibernates with the tab); each call passes the raw key and nothing is cached here.
//!
//! 1220 AES-GCM (encrypt 0/1, key, iv, additional data, data) -> ciphertext||tag / plaintext.
//! ponytail: ring's AES-GCM takes 128/256-bit keys, 96-bit IVs and full 128-bit tags only,
//! as Chromium (no 192-bit keys); other IV and tag lengths reject with NotSupportedError.

use crate::js::{Arg, Ret};
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_128_GCM, AES_256_GCM};

pub fn native(op: i32, a: &[Arg]) -> Ret {
    let none = Arg::None;
    let arg = |i: usize| a.get(i).unwrap_or(&none);
    match op {
        1220 => aes_gcm(arg(0).int() != 0, arg(1).bytes(), arg(2).bytes(), arg(3).bytes(), arg(4).bytes().to_vec()),
        _ => Ret::Throw(format!("unknown webcrypto op {op}")),
    }
}

fn aes_gcm(encrypt: bool, key: &[u8], iv: &[u8], aad: &[u8], mut data: Vec<u8>) -> Ret {
    let alg = match key.len() {
        16 => &AES_128_GCM,
        32 => &AES_256_GCM,
        _ => return Ret::Throw("OperationError: 192-bit AES keys are not supported".into()),
    };
    let Ok(key) = UnboundKey::new(alg, key) else { return Ret::Throw("OperationError: invalid AES key".into()) };
    let key = LessSafeKey::new(key);
    let Ok(nonce) = Nonce::try_assume_unique_for_key(iv) else {
        return Ret::Throw("NotSupportedError: only 96-bit AES-GCM IVs are supported".into());
    };
    if encrypt {
        match key.seal_in_place_append_tag(nonce, Aad::from(aad), &mut data) {
            Ok(()) => Ret::Bytes(data),
            Err(_) => Ret::Throw("OperationError: AES-GCM encryption failed".into()),
        }
    } else {
        match key.open_in_place(nonce, Aad::from(aad), &mut data) {
            Ok(plain) => {
                let n = plain.len();
                data.truncate(n);
                Ret::Bytes(data)
            }
            Err(_) => Ret::Throw("OperationError: The operation failed for an operation-specific reason".into()),
        }
    }
}
