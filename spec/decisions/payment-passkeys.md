# The owner registers payment passkeys at the node's own hostname

**Areas:** [RPC](../areas/rpc.md#payment-passkeys), [Wallet](../areas/wallet.md#pages), [Node](../areas/node.md#persistence)

## Facts

A node has one owner and can have several wallet addresses. A browser credential belongs to a relying party. A node reached through a front door serves no wallet there. An open wallet session can outlive the owner's presence.

## Decision

Use the node's own hostname as the relying party for all its addresses. Require the owner's login proof again before issuing a registration challenge. Ask for a platform payment credential with user verification and ES256. Accept only the WebAuthn none format, and validate the point before storing it. The node only needs the public key and credential metadata.

## Accepted

A hostname change leaves old credentials inactive. The owner can still remove them. A device without ES256 support cannot enroll. Without device attestation, the node makes no claim about the authenticator's manufacturer or where it keeps its key. The browser requests the payment extension, which registration alone cannot prove it honored.

## Rejected

- **One registration per asset.** The same owner controls all the addresses, and changing the default asset must not change who can register a credential.
- **Session alone.** A copied session could leave a lasting credential after logout.
- **Passkey login.** A payment credential does not recover the node identity. The phrase remains the owner's way in.
