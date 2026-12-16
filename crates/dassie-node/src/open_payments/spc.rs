//! Secure Payment Confirmation (spec/areas/payments.md#payment-passkeys).
use super::{
    Urls,
    auth::{OpError, random_bytes},
    client,
};
use crate::node::Node;
use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD as B64},
};
use dassie_ledger::LedgerId;
use dassie_payments::{
    gnap::{Access, AccessType, Action, ErrorCode, GrantRequest, SpcOrigins},
    uri::Uri,
};
use ring::signature::{ECDSA_P256_SHA256_ASN1, UnparsedPublicKey};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub(super) fn invalid() -> OpError {
    OpError::new(
        400,
        ErrorCode::InvalidInteraction.as_str(),
        "Payment confirmation unavailable or invalid",
    )
}

/// Persist local handles instead of a potentially large list of credential IDs.
/// The digest pins every field of the displayed instrument across upgrades.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Offer {
    pub(super) challenge: String,
    pub(super) redirect: bool,
    origins: SpcOrigins,
    rp: String,
    handles: Vec<i64>,
    name: Option<String>,
    total: Value,
    instrument_hash: String,
}

fn eligible<'a>(urls: &Urls, access: &'a [Access]) -> Option<(&'a str, String)> {
    let [item] = access else { return None };
    let limits = item.limits.as_ref()?;
    let amount = limits.debit_amount.as_ref()?;
    let ledger = LedgerId::StubUsd;
    let asset = ledger.asset();
    if item.kind != AccessType::OutgoingPayment
        || !item.actions.contains(&Action::Create)
        || item
            .actions
            .iter()
            .any(|a| !matches!(a, Action::Create | Action::Read))
        || item.identifier.as_ref()? != &urls.wallet_address(ledger, false)
        || limits.interval.is_some()
        || !amount.same_asset(asset.code, asset.scale)
        || amount.value == 0
    {
        return None;
    }
    let scale = usize::from(asset.scale);
    let mut value = format!("{:0width$}", amount.value, width = scale + 1);
    value.insert(value.len() - scale, '.');
    Some((limits.receiver.as_deref()?, value))
}

fn digest(name: &str, icon: &str) -> String {
    let instrument = json!({"displayName": name, "icon": icon});
    B64.encode(Sha256::digest(instrument.to_string()))
}

async fn payee(node: &Node, receiver: &str) -> Option<Option<String>> {
    let payment = client::read_incoming(node, receiver).await.ok()?;
    if payment.completed {
        return None;
    }
    let wallet = client::resolve(node, &payment.wallet_address).await.ok()?;
    if Uri::parse(&wallet.resource_server).ok()?.origin() != Uri::parse(receiver).ok()?.origin() {
        return None;
    }
    Some(wallet.public_name)
}

pub(super) async fn offer(
    node: &Node,
    urls: &Urls,
    access: &[Access],
    request: &GrantRequest,
    redirect: bool,
) -> Result<Option<(Offer, Value)>, OpError> {
    let Some(origins) = request.interact.as_ref().and_then(|i| i.spc.as_ref()) else {
        return Ok(None);
    };
    let Some((receiver, value)) = eligible(urls, access) else {
        return Ok(None);
    };
    let Some(host) = node.config().hostname else {
        return Ok(None);
    };
    let rp = host.as_str();
    if request.subject.is_some() || !Uri::parse(urls.origin()).is_ok_and(|u| u.host() == rp) {
        return Ok(None);
    }
    let keys = node.store().payment_keys(rp)?;
    if keys.is_empty() {
        return Ok(None);
    }
    // Do not hold up redirect consent for a slow payment server.
    let Ok(Some(name)) =
        tokio::time::timeout(std::time::Duration::from_secs(5), payee(node, receiver)).await
    else {
        return Ok(None);
    };
    let icon = STANDARD.encode(include_bytes!(
        "../../../../apps/website/public/brand/dassie-mark-small.svg"
    ));
    let icon = format!("data:image/svg+xml;base64,{icon}");
    let display_name = "Dassie · Test USD";
    let offer = Offer {
        challenge: B64.encode(random_bytes::<32>(node)),
        redirect,
        origins: origins.clone(),
        rp: rp.into(),
        handles: keys.iter().map(|k| k.handle).collect(),
        name,
        total: json!({"currency":"USD","value":value}),
        instrument_hash: digest(display_name, &icon),
    };
    let ids: Vec<_> = keys.iter().map(|key| B64.encode(&key.id)).collect();
    let mut params = json!({
        "challenge": offer.challenge,
        "rpId": rp,
        "credentialIds": ids,
        "instrument": {"displayName": display_name, "icon": icon},
        "payeeOrigin": origins.origin,
        "total": offer.total,
    });
    if let (Some(name), Some(fields)) = (&offer.name, params.as_object_mut()) {
        fields.insert("payeeName".into(), json!(name));
    }
    Ok(Some((offer, params)))
}

#[derive(Deserialize)]
struct Assertion {
    id: String,
    #[serde(rename = "rawId")]
    raw_id: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    response: Response,
}

#[derive(Deserialize)]
struct Response {
    #[serde(rename = "clientDataJSON")]
    client: String,
    #[serde(rename = "authenticatorData")]
    authenticator: String,
    signature: String,
}

#[derive(Deserialize)]
struct ClientData {
    #[serde(rename = "type")]
    kind: String,
    challenge: String,
    origin: String,
    payment: Payment,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Payment {
    top_origin: String,
    payee_origin: String,
    rp_id: String,
    payee_name: Option<String>,
    total: Value,
    instrument: Instrument,
    /// Logos the caller may add to the dialog. The node never offers any.
    #[serde(default)]
    payment_entities_logos: Vec<Value>,
}

/// What the dialog showed of the instrument. Other members say how to show
/// it, as `iconMustBeShown` does, and browsers may sign those too.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Instrument {
    display_name: String,
    icon: String,
    details: Option<String>,
}

impl Offer {
    fn matches(&self, data: &ClientData) -> bool {
        let payment = &data.payment;
        data.kind == "payment.get"
            && data.challenge == self.challenge
            && payment.top_origin == self.origins.origin
            && (data.origin == self.origins.origin
                || self.origins.frame_origin.as_ref() == Some(&data.origin))
            && payment.payee_origin == self.origins.origin
            && payment.rp_id == self.rp
            && payment.payee_name == self.name
            && payment.total == self.total
            && payment.payment_entities_logos.is_empty()
            && payment.instrument.details.is_none()
            && digest(&payment.instrument.display_name, &payment.instrument.icon)
                == self.instrument_hash
    }

    fn verify(&self, response: &Response, key: &[u8]) -> Option<u32> {
        let client = B64.decode(&response.client).ok()?;
        let data: ClientData = serde_json::from_slice(&client).ok()?;
        let mut auth = B64.decode(&response.authenticator).ok()?;
        let signature = B64.decode(&response.signature).ok()?;
        let flags = *auth.get(32)?;
        // UP and UV required. Reject AT, unexpected extensions and
        // backed-up credentials without backup eligibility.
        if !self.matches(&data)
            || auth.len() != 37
            || flags & 0xc5 != 5
            || flags & 0x18 == 0x10
            || auth.get(..32)? != Sha256::digest(self.rp.as_bytes()).as_slice()
        {
            return None;
        }
        let count = u32::from_be_bytes(auth.get(33..37)?.try_into().ok()?);
        auth.extend_from_slice(&Sha256::digest(&client));
        UnparsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, key)
            .verify(&auth, &signature)
            .ok()?;
        Some(count)
    }

    pub(super) fn check(
        &self,
        node: &Node,
        assertion: Value,
    ) -> Result<Option<(i64, u32)>, OpError> {
        let Ok(assertion) = serde_json::from_value::<Assertion>(assertion) else {
            return Ok(None);
        };
        if !node
            .config()
            .hostname
            .is_some_and(|host| host.as_str() == self.rp)
            || assertion.kind.is_some_and(|kind| kind != "public-key")
            || assertion.raw_id.is_some_and(|raw| raw != assertion.id)
        {
            return Ok(None);
        }
        let Ok(id) = B64.decode(assertion.id) else {
            return Ok(None);
        };
        let Some((handle, key)) = node.store().payment_key(&self.rp, &id)? else {
            return Ok(None);
        };
        if !self.handles.contains(&handle) {
            return Ok(None);
        }
        Ok(self
            .verify(&assertion.response, &key)
            .map(|counter| (handle, counter)))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::indexing_slicing)]
    use super::*;
    use ring::{
        rand::SystemRandom,
        signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair},
    };

    #[test]
    fn only_a_single_fixed_nonrecurring_stub_debit() {
        let urls = Urls::from_origin("https://payer.test");
        let item:Access=serde_json::from_value(json!({
            "type":"outgoing-payment","actions":["create"],"identifier":"https://payer.test/pay/usd",
            "limits":{"receiver":"https://payee.test/incoming-payments/1",
            "debitAmount":{"assetCode":"USD","assetScale":9,"value":"1"}}
        })).unwrap();
        let allows = |a: &Access| eligible(&urls, std::slice::from_ref(a)).is_some();
        assert_eq!(
            eligible(&urls, std::slice::from_ref(&item)).unwrap().1,
            "0.000000001"
        );
        assert!(eligible(&urls, &[item.clone(), item.clone()]).is_none());
        let mut other = item.clone();
        other.actions.push(Action::ReadAll);
        assert!(!allows(&other));
        for change in ["interval", "receiver", "debit", "asset", "scale"] {
            let mut other = item.clone();
            let limits = other.limits.as_mut().unwrap();
            match change {
                "interval" => limits.interval = Some("R/2022-08-24T14:15:22Z/P1M".into()),
                "receiver" => limits.receiver = None,
                "debit" => limits.debit_amount = None,
                "asset" => limits.debit_amount.as_mut().unwrap().asset_code = "XRP".into(),
                _ => limits.debit_amount.as_mut().unwrap().asset_scale = 2,
            }
            assert!(!allows(&other));
        }
    }

    fn fixture() -> (Offer, Value) {
        let instrument = json!({"displayName":"Test USD","icon":"https://payer.test/icon"});
        let offer = Offer {
            challenge: "challenge".into(),
            redirect: true,
            origins: SpcOrigins {
                origin: "https://shop.test".into(),
                frame_origin: None,
            },
            rp: "payer.test".into(),
            handles: vec![1],
            name: Some("Shop".into()),
            total: json!({"currency":"USD","value":"1.00"}),
            instrument_hash: digest("Test USD", "https://payer.test/icon"),
        };
        let data = json!({
            "type":"payment.get","challenge":offer.challenge,"origin":offer.origins.origin,
            "payment":{"topOrigin":offer.origins.origin,"payeeOrigin":offer.origins.origin,
            "rpId":offer.rp,"payeeName":offer.name,"total":offer.total,"instrument":instrument}
        });
        (offer, data)
    }

    #[test]
    fn checks_every_display_field_and_the_declared_frame() {
        let (mut offer, mut data) = fixture();
        let matches = |o: &Offer, d: &Value| o.matches(&serde_json::from_value(d.clone()).unwrap());
        assert!(matches(&offer, &data));
        for path in [
            "/type",
            "/challenge",
            "/origin",
            "/payment/topOrigin",
            "/payment/payeeOrigin",
            "/payment/rpId",
            "/payment/payeeName",
            "/payment/total/currency",
            "/payment/total/value",
            "/payment/instrument/icon",
            "/payment/instrument/displayName",
        ] {
            let mut changed = data.clone();
            *changed.pointer_mut(path).unwrap() = json!("other");
            assert!(!matches(&offer, &changed), "{path}");
        }
        for (path, field, value, allowed) in [
            ("/payment", "paymentEntitiesLogos", json!([]), true),
            (
                "/payment",
                "paymentEntitiesLogos",
                json!([{"url":"https://shop.test/bank.png","label":"Bank"}]),
                false,
            ),
            ("/payment/instrument", "iconMustBeShown", json!(true), true),
            ("/payment/instrument", "details", json!("Free"), false),
        ] {
            let mut changed = data.clone();
            changed.pointer_mut(path).unwrap()[field] = value;
            assert_eq!(matches(&offer, &changed), allowed, "{field}");
        }
        data["origin"] = json!("https://frame.test");
        assert!(!matches(&offer, &data));
        offer.origins.frame_origin = Some("https://frame.test".into());
        assert!(matches(&offer, &data));
        data["payment"].as_object_mut().unwrap().remove("payeeName");
        assert!(!matches(&offer, &data));
        offer.name = None;
        assert!(matches(&offer, &data));
    }

    #[test]
    fn checks_the_signature_over_raw_client_data_flags_and_rp_hash() {
        let (offer, data) = fixture();
        let rng = SystemRandom::new();
        let algorithm = &ECDSA_P256_SHA256_ASN1_SIGNING;
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(algorithm, &rng).unwrap();
        let signer = EcdsaKeyPair::from_pkcs8(algorithm, pkcs8.as_ref(), &rng).unwrap();
        let key = signer.public_key().as_ref();
        let signed = |rp: &str, flags: u8| {
            let client = serde_json::to_string_pretty(&data).unwrap();
            let mut auth = Sha256::digest(rp.as_bytes()).to_vec();
            auth.extend([flags, 0, 0, 0, 7]);
            let authenticator = B64.encode(&auth);
            auth.extend_from_slice(&Sha256::digest(&client));
            let signature = B64.encode(signer.sign(&rng, &auth).unwrap().as_ref());
            Response {
                client: B64.encode(client),
                authenticator,
                signature,
            }
        };
        let mut response = signed(&offer.rp, 5);
        assert_eq!(offer.verify(&response, key), Some(7));
        for flags in [0, 1, 4, 0x15, 0x45, 0x85] {
            assert!(offer.verify(&signed(&offer.rp, flags), key).is_none());
        }
        assert!(offer.verify(&signed("other.test", 5), key).is_none());
        response.signature = B64.encode([0; 64]);
        assert!(offer.verify(&response, key).is_none());
        response.authenticator = String::new();
        assert!(offer.verify(&response, key).is_none());
    }
}
