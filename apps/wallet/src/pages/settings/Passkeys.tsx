/** Payment passkeys (spec/areas/wallet.md#pages). Enrollment never changes login. */
import type { JSX } from "@solidjs/web";
import { createMemo, createSignal, For, onCleanup, Show } from "solid-js";
import { loadIdentity } from "@dassie/wasm/web";
import { dateTime } from "@dassie/ui/format";
import { useNodeData } from "@dassie/ui/node-data";
import { describe, useClient } from "@dassie/ui/rpc";
import { Card, ConfirmButton, ErrorText, Field } from "@dassie/ui/ui";
import { deriveCredentials } from "../../auth.ts";
import { PhraseEntry } from "../../onboard/phrase.tsx";
import { type Realm, realmOf } from "../../phrase.ts";

// A browser can implement WebAuthn and payments yet ignore the payment
// extension. Check SPC itself before asking for the owner's phrase.
async function paymentSupport(): Promise<boolean> {
  const request = window.PaymentRequest as typeof PaymentRequest & {
    securePaymentConfirmationAvailability?: () => Promise<string>;
    isSecurePaymentConfirmationAvailable?: () => Promise<boolean>;
  };
  if (!request || !window.PublicKeyCredential) return false;
  try {
    if (request.securePaymentConfirmationAvailability) {
      return await request.securePaymentConfirmationAvailability() ===
        "available";
    }
    return await request.isSecurePaymentConfirmationAvailable?.() === true;
  } catch {
    return false;
  }
}

export function Passkeys(): JSX.Element {
  const client = useClient();
  const data = useNodeData();
  const [version, refresh] = createSignal(0);
  const [adding, setAdding] = createSignal(false);
  const [editing, setEditing] = createSignal<bigint>();
  const [name, setName] = createSignal("");
  const [error, setError] = createSignal<string>();
  const list = createMemo(async () => {
    version();
    return await client.call("listPaymentPasskeys", {});
  });
  let enrollment: AbortController | undefined;
  onCleanup(() => enrollment?.abort());
  const reset = () => {
    enrollment?.abort();
    setName("");
    setEditing(undefined);
    setAdding(false);
    setError(undefined);
  };
  const change = async (id: bigint, rename: boolean) => {
    try {
      if (rename) {
        await client.call("renamePaymentPasskey", { id, name: name().trim() });
      } else await client.call("revokePaymentPasskey", { id });
      reset();
      refresh((n) => n + 1);
    } catch (failure) {
      setError(describe(failure));
    }
  };
  const enroll = async (phrase: string, realm: Realm) => {
    const label = name().trim();
    if (!label) return "Give this passkey a name.";
    if (new TextEncoder().encode(label).length > 64) {
      return "Use a shorter passkey name.";
    }
    const pending = new AbortController();
    enrollment = pending;
    try {
      const { loginProof } = deriveCredentials(
        await loadIdentity(),
        phrase,
        realm,
      );
      const options = await client.call("beginPaymentPasskey", { loginProof });
      if (options.rpId !== location.hostname) {
        return "Open the wallet at its own hostname.";
      }
      const credential = await navigator.credentials.create({
        signal: pending.signal,
        publicKey: {
          rp: { id: options.rpId, name: "Dassie" },
          user: {
            id: new Uint8Array(options.userId),
            name: label,
            displayName: label,
          },
          challenge: new Uint8Array(options.challenge),
          pubKeyCredParams: [{ type: "public-key", alg: -7 }],
          excludeCredentials: options.excludeIds.map((id) => ({
            type: "public-key",
            id: new Uint8Array(id),
          })),
          authenticatorSelection: {
            authenticatorAttachment: "platform",
            residentKey: "required",
            userVerification: "required",
          },
          extensions: {
            payment: { isPayment: true },
          } as AuthenticationExtensionsClientInputs,
          attestation: "none",
        },
      });
      if (
        !(credential instanceof PublicKeyCredential) ||
        !(credential.response instanceof AuthenticatorAttestationResponse)
      ) {
        return "Your browser could not create a payment passkey.";
      }
      if (pending.signal.aborted) return undefined;
      await client.call("finishPaymentPasskey", {
        name: label,
        rawId: new Uint8Array(credential.rawId),
        clientDataJson: new Uint8Array(credential.response.clientDataJSON),
        attestationObject: new Uint8Array(
          credential.response.attestationObject,
        ),
      });
      reset();
      refresh((n) => n + 1);
      return undefined;
    } catch (failure) {
      if (failure instanceof DOMException) {
        return failure.name === "InvalidStateError"
          ? "This device already has a passkey for this wallet."
          : "Your browser did not finish adding the passkey. You can try again.";
      }
      return describe(failure);
    }
  };
  const labelInput = () => (
    <Field
      label="Passkey name"
      for="passkey-name"
      hint="Use a name you will recognize, like My laptop."
    >
      <input
        id="passkey-name"
        data-testid="passkey-name"
        value={name()}
        maxlength="64"
        onInput={(e) => setName(e.currentTarget.value)}
      />
    </Field>
  );
  const cancel = () => <button type="button" onClick={reset}>Cancel</button>;
  const realm = () => realmOf(data.allocationScheme);
  const available = createMemo(paymentSupport);
  return (
    <Card title="Payment passkeys" testid="passkeys">
      <p class="muted">
        You still need your 20 words to sign in or restore this wallet. Payment
        confirmation is not available yet.
      </p>
      <ul class="sessions">
        <For each={list()?.passkeys}>
          {(key) => (
            <li data-testid="payment-passkey">
              <Show
                when={editing() === key.id}
                fallback={
                  <>
                    <div>{key.name}</div>
                    <div class="muted">
                      {key.rpId} · {dateTime(key.createdAtUnixMs)}
                      {key.rpId !== list()?.rpId &&
                        " · Inactive on this hostname"}
                    </div>
                    <div class="actions">
                      <button
                        type="button"
                        data-testid="rename-passkey"
                        onClick={() => {
                          reset();
                          setName(key.name);
                          setEditing(key.id);
                        }}
                      >
                        Rename
                      </button>
                      <ConfirmButton
                        label="Revoke"
                        title="Revoke this passkey?"
                        confirm="Revoke it"
                        tone="danger"
                        testid="revoke-passkey"
                        onConfirm={() => change(key.id, false)}
                      >
                        <p>
                          Your node will forget this passkey. You can remove the
                          copy on your device separately.
                        </p>
                      </ConfirmButton>
                    </div>
                  </>
                }
              >
                <form
                  onSubmit={(e) => {
                    e.preventDefault();
                    void change(key.id, true);
                  }}
                >
                  {labelInput()}
                  <div class="actions">
                    <button type="submit" data-testid="save-passkey">
                      Save
                    </button>
                    {cancel()}
                  </div>
                </form>
              </Show>
            </li>
          )}
        </For>
      </ul>
      <Show when={list()?.passkeys.length === 0}>
        <p class="muted" data-testid="passkeys-none">
          No payment passkeys yet.
        </p>
      </Show>
      <ErrorText message={error()} />
      <Show
        when={available() && list()?.rpId === location.hostname && realm()}
        fallback={
          <p>
            To add a passkey, open your node’s own hostname in a browser with
            payment passkey support.
          </p>
        }
      >
        {(known) => (
          <Show
            when={adding()}
            fallback={
              <button
                type="button"
                data-testid="add-passkey"
                onClick={() => {
                  reset();
                  setAdding(true);
                }}
              >
                Add a passkey
              </button>
            }
          >
            <p>
              This passkey belongs to the whole wallet. When payment
              confirmation is available, shops that know your wallet address may
              see its passkey IDs before you approve a payment. They could use
              these IDs to recognize you across shops.
            </p>
            {labelInput()}
            <PhraseEntry
              realm={known()}
              labels={{
                id: "passkey-phrase",
                input: "passkey-input",
                submit: "passkey-submit",
                error: "passkey-error",
                action: "Create payment passkey",
                pending: "Adding passkey…",
              }}
              onPhrase={(phrase) => enroll(phrase, known())}
              actions={cancel()}
            />
          </Show>
        )}
      </Show>
    </Card>
  );
}
