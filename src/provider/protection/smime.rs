//! A deliberately narrow S/MIME 4 profile. Trust comes only from a locally
//! pinned mailbox certificate, never the sender's embedded certificate set.
use crate::Result;
use aes_gcm::{Aes256Gcm, KeyInit, Nonce, aead::Aead};
use cms::{
    authenveloped_data::AuthEnvelopedData,
    cert::{CertificateChoices, IssuerAndSerialNumber},
    content_info::{CmsVersion, ContentInfo},
    enveloped_data::{
        EncryptedContentInfo, KeyTransRecipientInfo, RecipientIdentifier, RecipientInfo,
        RecipientInfos,
    },
    signed_data::{
        CertificateSet, EncapsulatedContentInfo, SignedData, SignerIdentifier, SignerInfo,
        SignerInfos,
    },
};
use const_oid::ObjectIdentifier as Oid;
use der::{
    Any, Decode, DecodePem, Encode, EncodePem, Sequence,
    asn1::{OctetString, SetOfVec},
    pem::LineEnding,
};
use rsa::{
    PrivateKey, PublicKey,
    pkcs1::RsaOaepParamsRef,
    pkcs8::{DecodePrivateKey, DecodePublicKey},
    traits::PublicKeyParts,
};
use serde_json::Value;
use sha2_cms::{Digest, Sha256};
use x509_cert::{Certificate, spki::AlgorithmIdentifierOwned as Algorithm};
use x509_parser::{extensions::GeneralName, parse_x509_certificate};
use zeroize::Zeroizing;

const DATA: Oid = Oid::new_unwrap("1.2.840.113549.1.7.1");
const SIGNED: Oid = Oid::new_unwrap("1.2.840.113549.1.7.2");
const AUTH_ENVELOPED: Oid = Oid::new_unwrap("1.2.840.113549.1.9.16.1.23");
const RSA: Oid = Oid::new_unwrap("1.2.840.113549.1.1.1");
const OAEP: Oid = Oid::new_unwrap("1.2.840.113549.1.1.7");
const RSA_SHA256: Oid = Oid::new_unwrap("1.2.840.113549.1.1.11");
const SHA256: Oid = Oid::new_unwrap("2.16.840.1.101.3.4.2.1");
const GCM: Oid = Oid::new_unwrap("2.16.840.1.101.3.4.1.46");
const DIGEST: Oid = Oid::new_unwrap("1.2.840.113549.1.9.4");
const TYPE: Oid = Oid::new_unwrap("1.2.840.113549.1.9.3");
const INVALID: &str = "Invalid or unsupported S/MIME data.";

fn identifier(cert: &Certificate) -> IssuerAndSerialNumber {
    IssuerAndSerialNumber {
        issuer: cert.tbs_certificate().issuer().clone(),
        serial_number: cert.tbs_certificate().serial_number().clone(),
    }
}

fn public(cert: &Certificate) -> Result<PublicKey> {
    let key = PublicKey::from_public_key_der(
        &cert.tbs_certificate().subject_public_key_info().to_der()?,
    )?;
    if key.size() < 256 {
        return Err(INVALID.into());
    }
    Ok(key)
}

pub(super) fn certificate(ring: &Value, address: &str, signing: bool) -> Result<Certificate> {
    if super::revoked(ring, address, "crt") {
        return Err(INVALID.into());
    }
    let cert = Certificate::from_pem(ring[address]["crt"].as_str().ok_or(INVALID)?)?;
    let der = cert.to_der()?;
    let (_, parsed) = parse_x509_certificate(&der).map_err(|_| INVALID)?;
    let names = parsed.subject_alternative_name()?.ok_or(INVALID)?;
    if !parsed.validity().is_valid()
        || !names
            .value
            .general_names
            .iter()
            .any(|n| matches!(n, GeneralName::RFC822Name(s) if s.eq_ignore_ascii_case(address)))
        || parsed.basic_constraints()?.is_some_and(|c| c.value.ca)
        || parsed
            .extended_key_usage()?
            .is_some_and(|e| !e.value.email_protection && !e.value.any)
        || parsed.key_usage()?.is_some_and(|u| {
            if signing {
                !u.value.digital_signature()
            } else {
                !u.value.key_encipherment()
            }
        })
    {
        return Err(INVALID.into());
    }
    public(&cert)?;
    Ok(cert)
}

/// What a certificate says about itself, valid or not.
pub(super) fn facts(pem: &str) -> Option<super::trust::Facts> {
    let cert = Certificate::from_pem(pem).ok()?;
    let der = cert.to_der().ok()?;
    let (_, parsed) = parse_x509_certificate(&der).ok()?;
    Some(super::trust::Facts {
        algorithm: public(&cert)
            .map(|key| format!("RSA {}", key.size() * 8))
            .unwrap_or_default(),
        fingerprint: super::trust::grouped(
            &Sha256::digest(&der)
                .iter()
                .map(|b| format!("{b:02X}"))
                .collect::<String>(),
        ),
        expires: Some(parsed.validity().not_after.timestamp()),
        issuer: crate::bidi::safe_identity(&parsed.issuer().to_string()),
    })
}

/// The certificate alone, whatever else its file held.
pub(super) fn public_pem(pem: &str) -> Result<String> {
    Ok(Certificate::from_pem(pem)?.to_pem(LineEnding::LF)?)
}

/// The signer's own certificate, which a signature carries. It proves nothing
/// until the user has compared its fingerprint and pinned it.
pub(super) fn embedded(signature: &[u8]) -> Option<String> {
    let info = ContentInfo::from_der(signature).ok()?;
    let signed: SignedData = info.content.decode_as().ok()?;
    let signer = signed.signer_infos.0.get(0)?;
    signed
        .certificates
        .as_ref()?
        .0
        .iter()
        .find_map(|choice| match choice {
            CertificateChoices::Certificate(cert)
                if signer.sid == SignerIdentifier::IssuerAndSerialNumber(identifier(cert)) =>
            {
                cert.to_pem(LineEnding::LF).ok()
            }
            _ => None,
        })
}

pub(super) fn private(ring: &Value, address: &str, cert: &Certificate) -> Result<PrivateKey> {
    let key = PrivateKey::from_pkcs8_pem(ring[address]["key"].as_str().ok_or(INVALID)?)?;
    if key.to_public_key() != public(cert)? {
        return Err(INVALID.into());
    }
    Ok(key)
}

pub(super) fn sign(cert: &Certificate, key: &PrivateKey, bytes: &[u8]) -> Result<Vec<u8>> {
    let digest_alg = Algorithm {
        oid: SHA256,
        parameters: None,
    };
    let mut digests = SetOfVec::new();
    digests.insert(digest_alg.clone())?;
    let mut certificates = SetOfVec::new();
    certificates.insert(CertificateChoices::Certificate(cert.clone()))?;
    let mut signers = SetOfVec::new();
    signers.insert(SignerInfo {
        version: CmsVersion::V1,
        sid: SignerIdentifier::IssuerAndSerialNumber(identifier(cert)),
        digest_alg,
        signed_attrs: None,
        signature_algorithm: Algorithm {
            oid: RSA,
            parameters: Some(Any::null()),
        },
        signature: OctetString::new(key.pkcs1v15_sign::<Sha256>(bytes)?)?,
        unsigned_attrs: None,
    })?;
    let signed = SignedData {
        version: CmsVersion::V1,
        digest_algorithms: digests,
        encap_content_info: EncapsulatedContentInfo {
            econtent_type: DATA,
            econtent: None,
        },
        certificates: Some(CertificateSet(certificates)),
        crls: None,
        signer_infos: SignerInfos(signers),
    };
    Ok(ContentInfo {
        content_type: SIGNED,
        content: Any::encode_from(&signed)?,
    }
    .to_der()?)
}

pub(super) fn verify(
    cert: &Certificate,
    signature: &[u8],
    detached: Option<&[u8]>,
) -> Result<Vec<u8>> {
    let info = ContentInfo::from_der(signature)?;
    if info.content_type != SIGNED {
        return Err(INVALID.into());
    }
    let signed: SignedData = info.content.decode_as()?;
    let body = match (signed.encap_content_info.econtent, detached) {
        (None, Some(data)) => data.to_vec(),
        (Some(data), None) => data.decode_as::<OctetString>()?.as_bytes().to_vec(),
        _ => return Err(INVALID.into()),
    };
    let signer = signed.signer_infos.0.get(0).ok_or(INVALID)?;
    if signed.encap_content_info.econtent_type != DATA
        || signed.signer_infos.0.len() != 1
        || signer.sid != SignerIdentifier::IssuerAndSerialNumber(identifier(cert))
        || signer.digest_alg.oid != SHA256
        || (signer.signature_algorithm.oid != RSA && signer.signature_algorithm.oid != RSA_SHA256)
    {
        return Err(INVALID.into());
    }
    let key = public(cert)?;
    if let Some(attrs) = &signer.signed_attrs {
        for (oid, expected) in [
            (TYPE, Any::encode_from(&DATA)?),
            (
                DIGEST,
                Any::encode_from(&OctetString::new(Sha256::digest(&body).to_vec())?)?,
            ),
        ] {
            let mut matches = attrs.iter().filter(|a| a.oid == oid);
            let values = &matches.next().ok_or(INVALID)?.values;
            if matches.next().is_some() || values.len() != 1 || values.get(0) != Some(&expected) {
                return Err(INVALID.into());
            }
        }
        key.pkcs1v15_verify::<Sha256>(&attrs.to_der()?, signer.signature.as_bytes())?;
    } else {
        key.pkcs1v15_verify::<Sha256>(&body, signer.signature.as_bytes())?;
    }
    Ok(body)
}

// RFC 5084 GCMParameters. The tag length is present because we use 16 bytes.
#[derive(Sequence)]
struct GcmParameters {
    nonce: OctetString,
    tag_length: u8,
}

fn transport() -> Result<Algorithm> {
    Ok(Algorithm {
        oid: OAEP,
        parameters: Some(Any::encode_from(&RsaOaepParamsRef::new::<Sha256>())?),
    })
}

pub(super) fn encrypt(recipients: &[Certificate], bytes: &[u8]) -> Result<Vec<u8>> {
    if recipients.is_empty() {
        return Err(INVALID.into());
    }
    let mut secret = Zeroizing::new([0u8; 32]);
    let mut iv = [0u8; 12];
    getrandom::fill(&mut *secret).map_err(|_| INVALID)?;
    getrandom::fill(&mut iv).map_err(|_| INVALID)?;
    let cipher = Aes256Gcm::new_from_slice(&*secret).map_err(|_| INVALID)?;
    let mut ciphertext = cipher
        .encrypt(&Nonce::from(iv), bytes)
        .map_err(|_| INVALID)?;
    let mac = ciphertext.split_off(ciphertext.len() - 16);
    let mut entries = SetOfVec::new();
    for cert in recipients {
        entries.insert(RecipientInfo::Ktri(KeyTransRecipientInfo {
            version: CmsVersion::V0,
            rid: RecipientIdentifier::IssuerAndSerialNumber(identifier(cert)),
            key_enc_alg: transport()?,
            enc_key: OctetString::new(public(cert)?.oaep_encrypt::<Sha256>(&*secret)?)?,
        }))?;
    }
    let params = GcmParameters {
        nonce: OctetString::new(iv.to_vec())?,
        tag_length: 16,
    };
    let envelope = AuthEnvelopedData {
        version: CmsVersion::V0,
        originator_info: None,
        recip_infos: RecipientInfos(entries),
        auth_encrypted_content_info: EncryptedContentInfo {
            content_type: DATA,
            content_enc_alg: Algorithm {
                oid: GCM,
                parameters: Some(Any::encode_from(&params)?),
            },
            encrypted_content: Some(OctetString::new(ciphertext)?),
        },
        auth_attrs: None,
        mac: OctetString::new(mac)?,
        unauth_attrs: None,
    };
    Ok(ContentInfo {
        content_type: AUTH_ENVELOPED,
        content: Any::encode_from(&envelope)?,
    }
    .to_der()?)
}

pub(super) fn opaque_signed(bytes: &[u8]) -> bool {
    ContentInfo::from_der(bytes).is_ok_and(|c| c.content_type == SIGNED)
}

pub(super) fn decrypt(cert: &Certificate, key: &PrivateKey, bytes: &[u8]) -> Result<Vec<u8>> {
    let info = ContentInfo::from_der(bytes)?;
    if info.content_type != AUTH_ENVELOPED {
        return Err(INVALID.into());
    }
    let envelope: AuthEnvelopedData = info.content.decode_as()?;
    let content = envelope.auth_encrypted_content_info;
    if content.content_type != DATA
        || content.content_enc_alg.oid != GCM
        || envelope.auth_attrs.is_some()
        || envelope.mac.as_bytes().len() != 16
    {
        return Err(INVALID.into());
    }
    let params: GcmParameters = content
        .content_enc_alg
        .parameters
        .as_ref()
        .ok_or(INVALID)?
        .decode_as()?;
    let iv: [u8; 12] = params.nonce.as_bytes().try_into()?;
    if params.tag_length != 16 {
        return Err(INVALID.into());
    }
    let rid = RecipientIdentifier::IssuerAndSerialNumber(identifier(cert));
    let alg = transport()?;
    let wrapped = envelope
        .recip_infos
        .0
        .iter()
        .find_map(|r| match r {
            RecipientInfo::Ktri(t) if t.rid == rid && t.key_enc_alg == alg => {
                Some(t.enc_key.as_bytes())
            }
            _ => None,
        })
        .ok_or(INVALID)?;
    let secret = Zeroizing::new(key.oaep_decrypt::<Sha256>(wrapped)?);
    let mut ciphertext = content
        .encrypted_content
        .ok_or(INVALID)?
        .as_bytes()
        .to_vec();
    ciphertext.extend_from_slice(envelope.mac.as_bytes());
    let cipher = Aes256Gcm::new_from_slice(&secret).map_err(|_| INVALID)?;
    Ok(cipher
        .decrypt(&Nonce::from(iv), ciphertext.as_slice())
        .map_err(|_| INVALID)?)
}
