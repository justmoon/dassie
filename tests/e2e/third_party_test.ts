/**
 * End to end (spec/areas/testing.md#end-to-end): the reference Open
 * Payments client, `@interledger/open-payments`, runs the full third-party
 * flow from one node to another, with consent given in the wallet.
 *
 * 1. On d2, a non-interactive grant and an incoming payment.
 * 2. On d1, an interactive outgoing-payment grant: Chrome, signed in to
 *    d1's wallet, opens the interaction and approves; the client's finish
 *    URI, served here, gets the interaction hash and reference.
 * 3. The client continues the grant, quotes on d1 for d2's incoming
 *    payment, and pays it with an outgoing payment.
 * 4. The payment completes, the receiver got it, and the grant's spend
 *    reads back.
 * 5. The owner revokes the grant on the Connected apps page, and its token
 *    stops working.
 * 6. A second request is denied: the wallet sends the owner nowhere, and
 *    the app learns it from the node, and cannot continue.
 */

import { test } from "node:test";
import { rejects } from "node:assert/strict";
import { shop } from "./spc_shop.ts";
import { assert, assertEquals } from "@std/assert";
import {
  createHash,
  createPrivateKey,
  generateKeyPairSync,
  type KeyObject,
  sign,
} from "node:crypto";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { getCACertificates, setDefaultCACertificates } from "node:tls";
import { createHeaders } from "@interledger/http-signature-utils";
import {
  createAuthenticatedClient,
  type Grant,
  isFinalizedGrantWithAccessToken,
  isPendingGrant,
  type PendingGrant,
} from "@interledger/open-payments";
import { serve } from "@dassie/dev/serve";
import { certificate, Scenario } from "@dassie/dev/scenario";
import { click, signIn, text, type, until } from "./browser.ts";
import { DASSIE, missingTools, PORT_OFFSETS, startBrowser } from "./harness.ts";

/** Ports of their own, beside the other suites'. */
const PORT_OFFSET = PORT_OFFSETS["third_party_test.ts"];
/** Several packets, within the credit the nodes extend each other. */
const AMOUNT = 250_000_000n;
/** What a quote for it debits: the probed one for one, less STREAM's 1%
 * slippage, rounded up. What the payment does not send goes back to the
 * grant once it completes. */
const QUOTED = 252_525_253n;

const missing = await missingTools();

/**
 * Makes `fetch` trust `ca`, until the returned function restores it, as in
 * open_payments_test.ts.
 */
function trustFetch(ca: string): () => void {
  const original = getCACertificates("default");
  setDefaultCACertificates([...original, ca]);
  return () => setDefaultCACertificates(original);
}

/**
 * The client's wallet address, its keys, and its finish URI, which keeps
 * the query the owner's return carries.
 */
async function serveClient(scenario: Scenario, jwk: object) {
  const layout = scenario.options.layout;
  const tls = await certificate(
    layout.tls,
    "third-party",
    ["localhost"],
    layout.caRoot,
  );
  // At a port from the system: it is known once the server listens, before
  // anything asks it.
  let origin = "";
  const finished: URLSearchParams[] = [];
  const server = await serve({
    port: 0,
    hostname: "127.0.0.1",
    cert: tls.certificatePem,
    key: tls.keyPem,
  }, (request) => {
    const url = new URL(request.url);
    if (url.pathname === "/client/jwks.json") {
      return Response.json({ keys: [jwk] });
    }
    if (url.pathname === "/client") {
      return Response.json({
        id: `${origin}/client`,
        publicName: "Budget App",
        assetCode: "USD",
        assetScale: 9,
        authServer: `${origin}/auth`,
        resourceServer: origin,
      });
    }
    if (url.pathname === "/finish") {
      finished.push(url.searchParams);
      return new Response("Back at the app.", {
        headers: { "content-type": "text/plain" },
      });
    }
    return new Response("Not Found", { status: 404 });
  });
  origin = `https://localhost:${server.addr.port}`;
  return {
    server,
    walletAddress: `${origin}/client`,
    finish: `${origin}/finish`,
    finished,
  };
}

/** The interaction hash (RFC 9635 §4.2.3), as unpadded base64url. */
async function interactionHash(parts: string[]): Promise<string> {
  const digest = await crypto.subtle.digest(
    "SHA-256",
    new TextEncoder().encode(parts.join("\n")),
  );
  return new Uint8Array(digest).toBase64({
    alphabet: "base64url",
    omitPadding: true,
  });
}

/**
 * Asks the authorization server at `url` for a grant, signed with the
 * client's key as the client library signs, but without the library: its
 * version refuses limits on both amounts, which Open Payments is changing
 * to allow and the node takes.
 */
async function requestGrant(
  url: string,
  body: object,
  privateKey: KeyObject,
  keyId: string,
): Promise<PendingGrant | Grant> {
  const text = JSON.stringify(body);
  const request = {
    method: "POST",
    url,
    headers: { "Content-Type": "application/json" },
    body: text,
  };
  const signature = await createHeaders({ request, privateKey, keyId });
  const reply = await fetch(url, {
    method: "POST",
    headers: { ...request.headers, ...signature },
    body: text,
  });
  assertEquals(reply.status, 200, await reply.clone().text());
  return await reply.json();
}

/** The HTTP status a client call failed with; it must fail. */
async function status(call: Promise<unknown>): Promise<number | undefined> {
  try {
    await call;
  } catch (error) {
    return (error as { status?: number }).status;
  }
  throw new Error("the call succeeded");
}

test("a third-party client pays from one node to another with consent", {
  skip: missing !== undefined,
}, async () => {
  const scenario = await Scenario.temporary("two-nodes", {
    dassie: DASSIE,
    portOffset: PORT_OFFSET,
  });
  const restore = trustFetch(await readFile(scenario.caFile, "utf8"));
  const { publicKey, privateKey } = generateKeyPairSync("ed25519");
  const jwk = {
    ...publicKey.export({ format: "jwk" }),
    kid: "app-key",
    alg: "EdDSA",
    use: "sig",
  };
  const app = await serveClient(scenario, jwk);
  const dir = await mkdtemp(join(tmpdir(), "dassie-third-party-"));
  const browser = await startBrowser(dir);
  try {
    const [d1, d2] = scenario.nodes;
    // `localhost`, which resolves on every system; the ports keep
    // the two apart.
    for (const node of [d1, d2]) {
      await node.rpc.call("setHostname", { hostname: "localhost" });
    }
    const payer = `https://localhost:${d1.httpsPort}`;
    const payee = `https://localhost:${d2.httpsPort}`;
    const op = await createAuthenticatedClient({
      walletAddressUrl: app.walletAddress,
      privateKey,
      keyId: "app-key",
    });

    // 1. An incoming payment on d2.
    const payeeAddress = await op.walletAddress.get({
      url: `${payee}/.well-known/pay`,
    });
    const incomingGrant = await op.grant.request(
      { url: payeeAddress.authServer },
      {
        access_token: {
          access: [{ type: "incoming-payment", actions: ["create", "read"] }],
        },
      },
    );
    assert(isFinalizedGrantWithAccessToken(incomingGrant));
    const incoming = await op.incomingPayment.create(
      {
        url: payeeAddress.resourceServer,
        accessToken: incomingGrant.access_token.value,
      },
      {
        walletAddress: payeeAddress.id,
        incomingAmount: {
          value: `${AMOUNT}`,
          assetCode: "USD",
          assetScale: 9,
        },
      },
    );

    // 2. An outgoing-payment grant on d1, which waits for the owner.
    const payerAddress = await op.walletAddress.get({
      url: `${payer}/.well-known/pay`,
    });
    const start = new Date(Date.now() - 60_000).toISOString();
    const pending = await op.grant.request({ url: payerAddress.authServer }, {
      access_token: {
        access: [
          {
            type: "outgoing-payment",
            actions: ["create", "read", "list"],
            identifier: payerAddress.id,
            limits: {
              debitAmount: {
                value: "1000000000",
                assetCode: "USD",
                assetScale: 9,
              },
              interval: `R/${start}/P1D`,
            },
          },
          { type: "quote", actions: ["create", "read"] },
        ],
      },
      interact: {
        start: ["redirect"],
        finish: { method: "redirect", uri: app.finish, nonce: "app-nonce" },
      },
    });
    assert(isPendingGrant(pending), "the grant waits for the owner");

    // The owner approves in the wallet.
    const page = await browser.newPage();
    await signIn(page, d1, payer);
    await page.goto(pending.interact.redirect, { waitUntil: "load" });
    await until(
      page,
      "the consent page names the app",
      () => text(page, "consent-client"),
      (name) => name === "Budget App",
    );
    // What the owner sends is firm; what arrives depends on the receiver,
    // whom the grant does not name; and a daily limit has no end.
    assertEquals(
      await text(page, "consent-send"),
      "Up to $ 1.00 a day from your USD wallet, fees and currency exchange included",
    );
    assert((await text(page, "consent-receive")).startsWith("Depends on"));
    assertEquals(
      await text(page, "consent-span"),
      "No end date. The limit renews every day until you revoke access.",
    );
    await click(page, "consent-approve");
    for (let tries = 0; app.finished.length === 0 && tries < 100; tries++) {
      await new Promise((resolve) => setTimeout(resolve, 100));
    }
    const back = app.finished[0];
    assert(back, "the owner came back to the app");
    const reference = back.get("interact_ref") ?? "";
    assertEquals(
      back.get("hash"),
      await interactionHash([
        "app-nonce",
        pending.interact.finish,
        reference,
        payerAddress.authServer,
      ]),
    );

    // 3. The client continues, quotes, and pays. The owner decided before
    // the app had the owner back, so it continues at once: the grant's
    // `wait` paces asking about a grant still waiting for the owner. A
    // quote needs a route to d2, which d1 has once the two peered.
    await scenario.until("the nodes peer", () => scenario.converged());
    const grant = await op.grant.continue({
      url: pending.continue.uri,
      accessToken: pending.continue.access_token.value,
    }, { interact_ref: reference });
    assert(isFinalizedGrantWithAccessToken(grant), "the grant is approved");
    const accessToken = grant.access_token.value;
    const quote = await op.quote.create(
      { url: payerAddress.resourceServer, accessToken },
      { walletAddress: payerAddress.id, receiver: incoming.id, method: "ilp" },
    );
    assertEquals(quote.debitAmount.value, `${QUOTED}`);
    assertEquals(quote.receiveAmount.value, `${AMOUNT}`);
    const created = await op.outgoingPayment.create(
      { url: payerAddress.resourceServer, accessToken },
      { walletAddress: payerAddress.id, quoteId: quote.id },
    );
    assertEquals(created.grantSpentDebitAmount?.value, `${QUOTED}`);

    // 4. It completes, and the receiver has it.
    let payment = created;
    for (let tries = 0; tries < 300; tries++) {
      payment = await op.outgoingPayment.get({ url: created.id, accessToken });
      if (payment.sentAmount.value === `${AMOUNT}` || payment.failed) break;
      await new Promise((resolve) => setTimeout(resolve, 100));
    }
    assertEquals(payment.failed, false);
    assertEquals(payment.sentAmount.value, `${AMOUNT}`);
    // The receiver counted each packet received as it posted it, before
    // its Fulfill went back to the payer (spec/decisions/own-fulfills.md).
    const receivedNow = () =>
      op.incomingPayment.get({
        url: incoming.id,
        accessToken: incomingGrant.access_token.value,
      });
    await scenario.until(
      "the receiver has it all",
      async () => (await receivedNow()).receivedAmount.value === `${AMOUNT}`,
    );
    const received = await receivedNow();
    assertEquals(received.receivedAmount.value, `${AMOUNT}`);
    assertEquals(received.completed, true);
    const spent = await op.outgoingPayment.getGrantSpentAmounts({
      url: payerAddress.resourceServer,
      accessToken,
    });
    assertEquals(spent.spentDebitAmount?.value, `${AMOUNT}`);

    // The owner sees the app among the connected ones.
    await page.goto(`${payer}/grants`, { waitUntil: "load" });
    await until(
      page,
      "the connected app shows what it spent",
      () => text(page, "grant-spent"),
      (spent) => spent.includes("$ 0.25 of $ 1.00 spent"),
    );

    // 5. The owner revokes it: the app's token no longer works.
    await click(page, "grant-revoke");
    await click(page, "grant-revoke-confirm");
    await until(
      page,
      "no app is connected",
      () => text(page, "grants-empty"),
      (empty) => empty !== "",
    );
    assertEquals(
      await status(op.outgoingPayment.get({ url: created.id, accessToken })),
      401,
    );

    // 6. Asked again, with a receive limit in cents for a receiver that
    // counts in billionths, next to the debit limit a receive limit needs:
    // the page warns that no payment fits, and the owner denies. The app
    // learns it on its return, and continuing is refused. The client library
    // refuses limits on both amounts, so the app asks without it.
    const again = await requestGrant(
      payerAddress.authServer,
      {
        access_token: {
          access: [{
            type: "outgoing-payment",
            actions: ["create"],
            identifier: payerAddress.id,
            limits: {
              receiver: incoming.id,
              debitAmount: {
                value: "1000000000",
                assetCode: "USD",
                assetScale: 9,
              },
              receiveAmount: { value: "100", assetCode: "USD", assetScale: 2 },
            },
          }],
        },
        client: app.walletAddress,
        interact: {
          start: ["redirect"],
          finish: { method: "redirect", uri: app.finish, nonce: "deny-nonce" },
        },
      },
      privateKey,
      "app-key",
    );
    assert(isPendingGrant(again));
    await page.goto(again.interact.redirect, { waitUntil: "load" });
    await until(
      page,
      "the consent page asks again",
      () => text(page, "consent-client"),
      (name) => name === "Budget App",
    );
    assert(
      (await text(page, "consent-limit-asset")).includes(
        "the limit counts USD to 2 decimal places, and the request counts it to 9 decimal places",
      ),
    );
    await click(page, "consent-deny");
    // A refusal sends the owner nowhere: the app chose that URL
    // (spec/areas/payments.md#the-owners-consent). It learns the answer
    // from the node.
    await until(
      page,
      "the consent page says it is denied",
      () => text(page, "consent-decided"),
      (decided) => decided.startsWith("The app gets nothing."),
    );
    assertEquals(app.finished.length, 1);
    assert(page.url().startsWith(payer), page.url());
    assertEquals(
      await status(op.grant.continue({
        url: again.continue.uri,
        accessToken: again.continue.access_token.value,
      })),
      401,
    );
  } finally {
    await browser.close();
    await app.server.shutdown();
    restore();
    await scenario.stop();
    await rm(dir, { recursive: true, force: true }).catch(() => {});
  }
});

test(
  "a shop confirms a fixed USD grant and can fall back to the same redirect",
  {
    skip: missing !== undefined,
  },
  async () => {
    const scenario = await Scenario.temporary("two-nodes", {
      dassie: DASSIE,
      portOffset: PORT_OFFSET,
    });
    const [d1, d2] = scenario.nodes;
    const dir = await mkdtemp(join(tmpdir(), "dassie-spc-"));
    const browser = await startBrowser(dir);
    const layout = scenario.options.layout;
    const tls = await certificate(
      layout.tls,
      "shop",
      ["localhost"],
      layout.caRoot,
    );
    const merchant = await shop({
      port: 0,
      ca: await readFile(scenario.caFile, "utf8"),
      cert: tls.certificatePem,
      key: tls.keyPem,
      payer: d1.url,
      payee: d2.url,
    });
    try {
      await scenario.until("the nodes peer", () => scenario.converged());
      await rejects(merchant.prepare(["spc"]), /invalid_interaction/);
      const page = await browser.newPage();
      await page.evaluateOnNewDocument(() => {
        Object.defineProperty(
          PaymentRequest,
          "securePaymentConfirmationAvailability",
          { value: () => Promise.resolve("available") },
        );
      });
      const cdp = await page.createCDPSession();
      await cdp.send("WebAuthn.enable");
      const { authenticatorId } = await cdp.send(
        "WebAuthn.addVirtualAuthenticator",
        {
          options: {
            protocol: "ctap2",
            transport: "internal",
            hasResidentKey: true,
            hasUserVerification: true,
            isUserVerified: true,
            automaticPresenceSimulation: true,
          },
        },
      );
      await signIn(page, d1);
      await page.goto(d1.url + "/settings");
      await text(page, "passkeys-none");
      await click(page, "add-passkey");
      await type(page, "passkey-name", "Shop test");
      await type(page, "passkey-input", d1.identity.phrase);
      await click(page, "passkey-submit");
      await text(page, "payment-passkey");
      // Linux Chromium does not show SPC. Sign the browser payload with the
      // test authenticator's synthetic credential and exercise the real AS.
      const { credentials: [credential] } = await cdp.send(
        "WebAuthn.getCredentials",
        { authenticatorId },
      );
      const key = createPrivateKey({
        key: Buffer.from(credential.privateKey, "base64"),
        format: "der",
        type: "pkcs8",
      });
      const id = Buffer.from(credential.credentialId, "base64").toString(
        "base64url",
      );
      const proof = (offer: Record<string, unknown>, count: number) => {
        const { challenge, credentialIds, ...details } = offer;
        assertEquals(credentialIds, [id]);
        assertEquals(details.total, { currency: "USD", value: "1.000000000" });
        assertEquals(details.payeeOrigin, merchant.origin);
        assertEquals(details.payeeName, "d2");
        const client = Buffer.from(
          JSON.stringify({
            type: "payment.get",
            challenge,
            origin: merchant.origin,
            payment: { ...details, topOrigin: merchant.origin },
          }),
        );
        const auth = Buffer.concat([
          createHash("sha256").update(String(details.rpId)).digest(),
          Buffer.from([5, 0, 0, 0, credential.signCount + count]),
        ]);
        const signature = sign(
          "sha256",
          Buffer.concat([auth, createHash("sha256").update(client).digest()]),
          key,
        );
        return {
          id,
          response: {
            authenticatorData: auth.toString("base64url"),
            clientDataJSON: client.toString("base64url"),
            signature: signature.toString("base64url"),
          },
        };
      };
      const first = await merchant.prepare(["spc"]);
      assertEquals(first.interact.redirect, undefined);
      assert(first.interact.spc);
      const spc = proof(first.interact.spc, 1);
      await rejects(
        first.resume({ interact_ref: "other", spc }),
        /invalid_request/,
      );
      assertEquals(await first.pay({ spc }), "990000000");
      await rejects(first.resume({ spc }), /invalid_interaction/);
      const second = await merchant.prepare();
      assert(second.interact.spc && second.interact.redirect);
      await rejects(
        second.resume({ spc: proof(second.interact.spc, 1) }),
        /invalid_interaction/,
      );
      await rejects(
        second.resume({ spc: proof(second.interact.spc, 2) }),
        /invalid_interaction/,
      );
      await page.goto(second.interact.redirect);
      await text(page, "consent-client");
      await click(page, "consent-approve");
      await text(page, "consent-decided");
      assertEquals(await second.pay({}), "990000000");
      // A client of the Open Payments draft names no origin.
      const draft = await merchant.prepare(["spc", "redirect"], false);
      assert(draft.interact.redirect);
      assertEquals(draft.interact.spc, undefined);
      await rejects(merchant.prepare(["spc"], false), /invalid_interaction/);
      const last = await merchant.prepare(["spc"]);
      assert(last.interact.spc);
      const revoked = proof(last.interact.spc, 2);
      const { passkeys: [passkey] } = await d1.rpc.call(
        "listPaymentPasskeys",
        {},
      );
      await d1.rpc.call("revokePaymentPasskey", { id: passkey.id });
      await rejects(last.resume({ spc: revoked }), /invalid_interaction/);
      await rejects(last.resume({}), /request_denied/);
      assertEquals((await merchant.prepare()).interact.spc, undefined);
    } finally {
      await browser.close();
      await merchant.close();
      await scenario.stop();
      await rm(dir, { recursive: true, force: true });
    }
  },
);
