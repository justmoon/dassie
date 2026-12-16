# A shop may ask for a payment passkey on its first eligible grant

**Areas:** [Payments](../areas/payments.md#payment-passkeys)

## Facts

A browser needs a list of credential IDs before it can show payment confirmation. Those IDs can identify the same owner across sites. The browser shows an amount in a currency and signs the shop origin and the payment details. It has no separate field for a repeating spending limit.

## Decision

Let any authenticated client with an eligible request try SPC once the owner registers a [payment passkey](payment-passkeys.md). Explain the disclosure before enrollment. Limit offers to a fixed receiver and a nonrenewing debit cap on the development USD ledger. Use the grant's existing secret state and lifetime so redirect and passkey approval compete for one decision.

## Accepted

A shop that knows a wallet address can learn the owner's stable credential IDs even if the owner never pays there. Revoking a credential stops future use and disclosure by the node. It cannot recall IDs a shop has seen.

## Rejected

- **Only previously approved clients.** A first checkout would always take the owner away from the shop.
- **Treat any three letters as a currency.** Browser acceptance cannot establish that an asset has an ISO 4217 currency code.
- **Open-ended or repeating access.** A single amount would hide how much the app may spend over time.
