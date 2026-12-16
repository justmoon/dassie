//! WebAuthn registration with no device attestation. Accept only the
//! ES256 public key format the payment verifier can use. See
//! https://www.w3.org/TR/webauthn-3/#sctn-registering-a-new-credential.
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use minicbor::Decoder;
use serde::Deserialize;
use sha2::{Digest as _, Sha256};

use crate::rpc::proto::FinishPaymentPasskeyRequest;
use crate::store::passkeys::{Credential, MAX_ID_BYTES};

const MAX_CLIENT_BYTES: usize = 4096;
const MAX_ATTESTATION_BYTES: usize = 8192;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClientData<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    challenge: &'a str,
    origin: &'a str,
    #[serde(default)]
    cross_origin: bool,
    top_origin: Option<&'a str>,
}

pub(super) fn verify<'a>(
    request: &'a FinishPaymentPasskeyRequest,
    challenge: &[u8; 32],
    origin: &str,
    rp: &str,
) -> Option<Credential<'a>> {
    if request.client_data_json.len() > MAX_CLIENT_BYTES
        || request.attestation_object.len() > MAX_ATTESTATION_BYTES
        || !(1..=MAX_ID_BYTES).contains(&request.raw_id.len())
    {
        return None;
    }
    let client: ClientData<'_> = serde_json::from_slice(&request.client_data_json).ok()?;
    if client.kind != "webauthn.create"
        || client.challenge != URL_SAFE_NO_PAD.encode(challenge)
        || client.origin != origin
        || client.cross_origin
        || client.top_origin.is_some()
    {
        return None;
    }
    let data = auth_data(&request.attestation_object)?;
    let (hash, rest) = data.split_at_checked(32)?;
    let (&flags, rest) = rest.split_first()?;
    // UP, UV and attested credential data. A backup requires eligibility.
    if hash != Sha256::digest(rp.as_bytes()).as_slice()
        || flags & 0x45 != 0x45
        || flags & 0x18 == 0x10
    {
        return None;
    }
    let (count, rest) = rest.split_at_checked(4)?;
    let sign_count = u32::from_be_bytes(count.try_into().ok()?);
    let (_, rest) = rest.split_at_checked(16)?; // AAGUID
    let (length, rest) = rest.split_at_checked(2)?;
    let (id, rest) =
        rest.split_at_checked(usize::from(u16::from_be_bytes(length.try_into().ok()?)))?;
    if id != request.raw_id {
        return None;
    }
    let mut decoder = Decoder::new(rest);
    let public_key = point(&mut decoder)?;
    if flags & 0x80 != 0 {
        // Authenticator extensions are optional and have no authority here.
        let entries = decoder.map().ok()??;
        if entries > 16 {
            return None;
        }
        for _ in 0..entries {
            decoder.str().ok()?;
            decoder.skip().ok()?;
        }
    }
    (decoder.position() == rest.len()).then_some(Credential {
        id,
        public_key,
        sign_count,
    })
}

fn auth_data(bytes: &[u8]) -> Option<&[u8]> {
    let mut decoder = Decoder::new(bytes);
    if decoder.map().ok()?? != 3 {
        return None;
    }
    let (mut fmt, mut statement, mut data) = (false, false, None);
    for _ in 0..3 {
        match decoder.str().ok()? {
            "fmt" => fmt = decoder.str().ok()? == "none",
            "attStmt" => statement = decoder.map().ok()?? == 0,
            "authData" => data = Some(decoder.bytes().ok()?),
            _ => return None,
        }
    }
    if !fmt || !statement || decoder.position() != bytes.len() {
        return None;
    }
    data
}

// COSE EC2, ES256, P-256, with both full-width coordinates. Reject
// duplicate labels, additional fields and points outside the curve.
fn point(decoder: &mut Decoder<'_>) -> Option<[u8; 65]> {
    if decoder.map().ok()?? != 5 {
        return None;
    }
    let (mut ec2, mut es256, mut p256, mut x, mut y) = (false, false, false, None, None);
    for _ in 0..5 {
        match decoder.i32().ok()? {
            1 => ec2 = decoder.i32().ok()? == 2,
            3 => es256 = decoder.i32().ok()? == -7,
            -1 => p256 = decoder.i32().ok()? == 1,
            -2 => x = Some(decoder.bytes().ok()?),
            -3 => y = Some(decoder.bytes().ok()?),
            _ => return None,
        }
    }
    if !ec2 || !es256 || !p256 {
        return None;
    }
    let mut key = [0; 65];
    let (tag, coords) = key.split_first_mut()?;
    *tag = 4;
    let (left, right) = coords.split_at_mut_checked(32)?;
    let x: &[u8; 32] = x?.try_into().ok()?;
    let y: &[u8; 32] = y?.try_into().ok()?;
    left.copy_from_slice(x);
    right.copy_from_slice(y);
    p256::PublicKey::from_sec1_bytes(&key).ok()?;
    Some(key)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::indexing_slicing)]
    use super::*;
    use dassie_node_core::hex::decode_exact;

    const ORIGIN: &str = "https://d1.localhost:5001";
    const RP: &str = "d1.localhost";
    const NONCE: [u8; 32] = [1; 32];

    fn request(flags: u8) -> FinishPaymentPasskeyRequest {
        let mut data = Sha256::digest(RP.as_bytes()).to_vec();
        data.push(flags);
        data.extend([0; 20]);
        data.extend([0, 2, 7, 8]);
        // P-256 generator, encoded as a COSE EC2 key.
        data.extend([0xa5, 1, 2, 3, 0x26, 0x20, 1, 0x21, 0x58, 32]);
        data.extend(
            decode_exact::<32>("6b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c296")
                .unwrap(),
        );
        data.extend([0x22, 0x58, 32]);
        data.extend(
            decode_exact::<32>("4fe342e2fe1a7f9b8ee7eb4a7c0f9e162bce33576b315ececbb6406837bf51f5")
                .unwrap(),
        );
        let mut obj = b"\xa3cfmtdnonegattStmt\xa0hauthData\x58".to_vec();
        obj.push(u8::try_from(data.len()).unwrap());
        obj.extend(data);
        FinishPaymentPasskeyRequest {
            name: "Test".into(),
            raw_id: vec![7, 8],
            attestation_object: obj,
            client_data_json: serde_json::to_vec(&serde_json::json!({
                "type":"webauthn.create","origin":ORIGIN,"challenge":URL_SAFE_NO_PAD.encode(NONCE),
                "crossOrigin":false
            }))
            .unwrap(),
        }
    }

    #[test]
    fn checks_registration_context_and_authenticator() {
        let mut r = request(0x45);
        assert!(verify(&r, &NONCE, ORIGIN, RP).is_some());
        assert!(verify(&r, &[2; 32], ORIGIN, RP).is_none());
        assert!(verify(&r, &NONCE, "https://d1.localhost", RP).is_none());
        assert!(verify(&r, &NONCE, ORIGIN, "d2.localhost").is_none());
        for flags in [0x41, 0x44, 0x05, 0x55, 0xc5] {
            assert!(verify(&request(flags), &NONCE, ORIGIN, RP).is_none());
        }
        r.raw_id.push(0);
        assert!(verify(&r, &NONCE, ORIGIN, RP).is_none());
    }

    #[test]
    fn refuses_bad_points_trailing_data_and_truncation() {
        let mut r = request(0x45);
        r.attestation_object.push(0);
        assert!(verify(&r, &NONCE, ORIGIN, RP).is_none());
        r.attestation_object.pop();
        *r.attestation_object.last_mut().unwrap() ^= 1;
        assert!(verify(&r, &NONCE, ORIGIN, RP).is_none());
        while r.attestation_object.pop().is_some() {
            assert!(verify(&r, &NONCE, ORIGIN, RP).is_none());
        }
    }
}
