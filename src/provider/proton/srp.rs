//! Proton SRP v3/v4. Integers on the wire are little-endian, padded to 2048 bits.
//! The trust anchor and signed test modulus come from ProtonMail/go-srp.
use super::*;
use crypto_bigint::{
    modular::{FixedMontyForm, FixedMontyParams},
    Odd, U2048, U4096,
};
use pgp::composed::{CleartextSignedMessage, Deserializable, SignedPublicKey};
use sha2::{Digest, Sha512};

fn expand(parts: &[&[u8]]) -> [u8; 256] {
    let mut out = [0; 256];
    for (i, chunk) in out.chunks_mut(64).enumerate() {
        let mut h = Sha512::new();
        for part in parts {
            h.update(part);
        }
        h.update([i as u8]);
        chunk.copy_from_slice(&h.finalize());
    }
    out
}
pub(super) fn hash(password: &str, salt: &[u8]) -> Result<Zeroizing<String>> {
    let salt = salt.try_into().map_err(|_| "Invalid Proton salt")?;
    let hash =
        bcrypt::hash_with_salt(password, 10, salt)?.format_for_version(bcrypt::Version::TwoY);
    Ok(Zeroizing::new(hash))
}
pub(super) fn proof(
    info: &Value,
    password: &str,
    random: &[u8; 256],
) -> Result<(String, String, String)> {
    if !matches!(info["Version"].as_u64(), Some(3 | 4)) {
        return Err("Unsupported Proton SRP version.".into());
    }
    let signed = CleartextSignedMessage::from_string(&val(info, "/Modulus"))?.0;
    let key = SignedPublicKey::from_string(include_str!("modulus.asc"))?.0;
    signed.verify(&key.primary_key)?;
    let modulus = B64.decode(signed.signed_text().trim())?;
    let server = B64.decode(val(info, "/ServerEphemeral"))?;
    if modulus.len() != 256 || modulus[255] < 128 || modulus[0] & 7 != 3 || server.len() != 256 {
        return Err("Invalid Proton SRP parameters.".into());
    }
    let n = U2048::from_le_slice(&modulus);
    let b = U2048::from_le_slice(&server);
    if b <= U2048::ONE || b >= n.wrapping_sub(&U2048::ONE) {
        return Err("Invalid Proton server ephemeral.".into());
    }
    let params = FixedMontyParams::new(Odd::new(n).unwrap());
    let mont = |v: &U2048| FixedMontyForm::new(v, &params);
    let g = U2048::from(2u8);
    let upper = n.wrapping_sub(&U2048::ONE);
    let half = n.shr_vartime(1);
    // Lucas test for a safe-prime group with generator 2 (go-srp).
    if mont(&g).pow(&half).retrieve() != upper {
        return Err("Invalid Proton group.".into());
    }
    let mut salt = B64.decode(val(info, "/Salt"))?;
    salt.extend_from_slice(b"proton");
    let hashed = hash(password, &salt)?;
    let x = Zeroizing::new(U2048::from_le_slice(&expand(&[
        hashed.as_bytes(),
        &modulus,
    ])));
    let mut a = Zeroizing::new(U2048::from_le_slice(random));
    let public = loop {
        if *a > U2048::from(4096u32) && *a < upper {
            let candidate = mont(&g).pow(&a).retrieve();
            if candidate > U2048::ONE && candidate < upper {
                break candidate.to_le_bytes();
            }
        }
        let mut next = Zeroizing::new([0u8; 256]);
        getrandom::fill(&mut *next).map_err(|_| "Secure randomness unavailable.")?;
        *a = U2048::from_le_slice(&*next);
    };
    let k = mont(&U2048::from_le_slice(&expand(&[
        &g.to_le_bytes(),
        &modulus,
    ])))
    .retrieve();
    if k <= U2048::ONE || k >= upper {
        return Err("Invalid Proton multiplier.".into());
    }
    let u = U2048::from_le_slice(&expand(&[&public, &server]));
    let base = mont(&b) - mont(&k) * mont(&g).pow(&x);
    if base.retrieve() == U2048::ZERO || u == U2048::ZERO {
        return Err("Invalid Proton challenge.".into());
    }
    let product: Zeroizing<U4096> = Zeroizing::new(u.concatenating_mul(&x));
    let exponent = Zeroizing::new(product.wrapping_add(&a.resize()));
    let shared = Zeroizing::new(base.pow(&exponent).retrieve().to_le_bytes());
    let client = expand(&[&public, &server, shared.as_slice()]);
    let expected = expand(&[&public, &client, shared.as_slice()]);
    Ok((B64.encode(public), B64.encode(client), B64.encode(expected)))
}
