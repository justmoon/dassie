//! Owner enrollment for payment credentials (spec/areas/rpc.md#payment-passkeys).
mod registration;

use super::{
    RpcError,
    proto::{self, request::Method, response},
};
use crate::node::{Node, PasskeyRegistration, lock};
use crate::store::passkeys::{MAX_NAME_BYTES, MAX_PASSKEYS};
use dassie_node_core::{session::SessionId, urls};

const REGISTRATION_MS: u64 = 120_000;

fn consume(
    pending: &mut Option<PasskeyRegistration>,
    session: SessionId,
    origin: &str,
    now: u64,
) -> Option<PasskeyRegistration> {
    pending
        .take_if(|p| p.session == session)
        .filter(|p| now < p.expires_at_ms && origin == p.origin)
}

fn name(input: &str) -> Result<&str, RpcError> {
    let value = input.trim();
    if value.is_empty() || value.len() > MAX_NAME_BYTES || value.chars().any(char::is_control) {
        return Err(RpcError::invalid("Use a short name without line breaks."));
    }
    Ok(value)
}

fn begin(
    node: &Node,
    session: SessionId,
    proof: &[u8],
) -> Result<proto::BeginPaymentPasskeyResponse, RpcError> {
    let key = node.node_key().ok_or_else(RpcError::unauthenticated)?;
    if !key.login_secret().verify_proof(proof) {
        return Err(RpcError::invalid(
            "The passphrase does not match this wallet.",
        ));
    }
    let host = node
        .config()
        .hostname
        .ok_or_else(|| RpcError::precondition("Set a hostname first."))?;
    let origin = urls::node_url(Some(&host), node.ports().1)
        .ok_or_else(|| RpcError::precondition("Set a hostname first."))?;
    if node.store().passkeys().map_err(RpcError::internal)?.len() >= MAX_PASSKEYS as usize {
        return Err(RpcError::exhausted(
            "Revoke a passkey before adding another.",
        ));
    }
    let rp_id = host.as_str().to_owned();
    let exclude_ids = node
        .store()
        .excluded_credentials(&rp_id)
        .map_err(RpcError::internal)?;
    let mut challenge = [0; 32];
    let mut user_id = vec![0; 32];
    node.with_rng(|rng| {
        rng.fill_bytes(&mut challenge);
        rng.fill_bytes(&mut user_id);
    });
    *lock(&node.passkey_registration) = Some(PasskeyRegistration {
        session,
        challenge,
        origin,
        expires_at_ms: node.now_ms().saturating_add(REGISTRATION_MS),
    });
    Ok(proto::BeginPaymentPasskeyResponse {
        rp_id,
        challenge: challenge.to_vec(),
        user_id,
        exclude_ids,
    })
}

fn finish(
    node: &Node,
    session: SessionId,
    request: &proto::FinishPaymentPasskeyRequest,
) -> Result<(), RpcError> {
    let expired = || RpcError::precondition("Start adding the passkey again.");
    let now = node.now_ms();
    let host = node.config().hostname.ok_or_else(expired)?;
    let origin = urls::node_url(Some(&host), node.ports().1).ok_or_else(expired)?;
    let pending = consume(&mut lock(&node.passkey_registration), session, &origin, now)
        .ok_or_else(expired)?;
    let name = name(&request.name)?;
    let credential =
        registration::verify(request, &pending.challenge, &pending.origin, host.as_str())
            .ok_or_else(|| RpcError::invalid("Could not verify the payment passkey."))?;
    if !node
        .store()
        .add_passkey(host.as_str(), name, &credential, now)
        .map_err(RpcError::internal)?
    {
        return Err(RpcError::precondition(
            "This passkey is already registered or the list is full.",
        ));
    }
    Ok(())
}

pub(super) fn dispatch(
    node: &Node,
    session: Option<SessionId>,
    method: Method,
) -> Result<response::Method, RpcError> {
    use response::Method as Answer;
    let missing = || RpcError::not_found("No such payment passkey.");
    let browser = || {
        session
            .ok_or_else(|| RpcError::precondition("Open the wallet in a browser to add a passkey."))
    };
    Ok(match method {
        Method::BeginPaymentPasskey(r) => {
            Answer::BeginPaymentPasskey(begin(node, browser()?, &r.login_proof)?)
        }
        Method::FinishPaymentPasskey(r) => {
            finish(node, browser()?, &r)?;
            Answer::FinishPaymentPasskey(proto::FinishPaymentPasskeyResponse {})
        }
        Method::ListPaymentPasskeys(_) => {
            let passkeys = node
                .store()
                .passkeys()
                .map_err(RpcError::internal)?
                .into_iter()
                .map(|p| proto::PaymentPasskey {
                    id: p.id,
                    name: p.name,
                    rp_id: p.rp_id,
                    created_at_unix_ms: p.created_at_ms,
                })
                .collect();
            let rp_id = node
                .config()
                .hostname
                .map(|h| h.as_str().to_owned())
                .unwrap_or_default();
            Answer::ListPaymentPasskeys(proto::ListPaymentPasskeysResponse { rp_id, passkeys })
        }
        Method::RenamePaymentPasskey(r) => {
            let id = i64::try_from(r.id).map_err(|_| missing())?;
            if !node
                .store()
                .rename_passkey(id, name(&r.name)?)
                .map_err(RpcError::internal)?
            {
                return Err(missing());
            }
            Answer::RenamePaymentPasskey(proto::RenamePaymentPasskeyResponse {})
        }
        Method::RevokePaymentPasskey(r) => {
            let id = i64::try_from(r.id).map_err(|_| missing())?;
            if !node
                .store()
                .revoke_passkey(id)
                .map_err(RpcError::internal)?
            {
                return Err(missing());
            }
            Answer::RevokePaymentPasskey(proto::RevokePaymentPasskeyResponse {})
        }
        _ => return Err(RpcError::invalid("Unknown passkey method.")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_same_session_can_consume_a_live_challenge_once() {
        let session = SessionId([1; 32]);
        let origin = "https://d1.localhost:5001";
        let new = || {
            Some(PasskeyRegistration {
                session,
                challenge: [0; 32],
                origin: origin.into(),
                expires_at_ms: 100,
            })
        };
        let mut pending = new();
        assert!(consume(&mut pending, SessionId([2; 32]), origin, 99).is_none());
        assert!(consume(&mut pending, session, origin, 99).is_some());
        assert!(consume(&mut pending, session, origin, 99).is_none());
        assert!(consume(&mut new(), session, origin, 100).is_none());
        assert!(consume(&mut new(), session, "https://d2.localhost:5002", 99).is_none());
    }
}
