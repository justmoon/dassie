/** A loopback-only merchant for the two-node scenario. Run in the dev
 * shell with node tests/e2e/spc_shop.ts (spec/areas/testing.md#end-to-end).
 * The browser never gets the client's signing key or a grant token. */
import { generateKeyPairSync, randomUUID } from "node:crypto";
import { readFile } from "node:fs/promises";
import { setTimeout as delay } from "node:timers/promises";
import { createHeaders } from "@interledger/http-signature-utils";
import { Agent, fetch } from "undici";
import { serve } from "@dassie/dev/serve";

type Token = { access_token: { value: string } };
type Pending = {
  continue: Token & { uri: string };
  interact: { redirect?: string; spc?: Record<string, unknown> };
};
type Payment = {
  id: string;
  receivedAmount: { value: string };
  failed?: boolean;
};
const asset = { assetCode: "USD", assetScale: 9 };
const price = "990000000";

export async function shop(
  options: {
    port: number;
    ca: string;
    cert: string;
    key: string;
    payer: string;
    payee: string;
  },
) {
  const { publicKey, privateKey } = generateKeyPairSync("ed25519");
  const keyId = "shop";
  const jwk = {
    ...publicKey.export({ format: "jwk" }),
    kid: keyId,
    alg: "EdDSA",
    use: "sig",
  };
  const dispatcher = new Agent({
    connect: {
      ca: options.ca,
      lookup: (_host, _options, callback) => callback(null, "127.0.0.1", 4),
      autoSelectFamily: false,
    },
  });
  const { payer, payee } = options;
  async function signed<T>(
    url: string,
    payload?: object,
    token?: string,
  ): Promise<T> {
    if (![payer, payee].includes(new URL(url).origin)) {
      throw new Error("Unexpected payment server");
    }
    const headers: Record<string, string> = {};
    if (token) headers.Authorization = "GNAP " + token;
    if (payload) headers["Content-Type"] = "application/json";
    const request = {
      url,
      method: payload ? "POST" : "GET",
      headers,
      body: JSON.stringify(payload),
    };
    const signature = await createHeaders({ request, privateKey, keyId });
    const reply = await fetch(url, {
      method: request.method,
      headers: { ...headers, ...signature },
      body: request.body,
      dispatcher,
      redirect: "error",
    });
    if (!reply.ok) throw new Error(await reply.text());
    return await reply.json() as T;
  }

  let origin = "";
  const grant = (node: string, access: object) =>
    signed<Token>(node + "/gnap", {
      client: origin + "/client",
      access_token: { access: [access] },
    });
  async function prepare(start = ["spc", "redirect"], named = true) {
    const receive = await grant(payee, {
      type: "incoming-payment",
      actions: ["create", "read"],
    });
    const incoming = await signed<Payment>(payee + "/incoming-payments", {
      walletAddress: payee + "/pay/usd",
      incomingAmount: { ...asset, value: price },
    }, receive.access_token.value);
    const walletAddress = payer + "/pay/usd";
    const quotes = await grant(payer, {
      type: "quote",
      actions: ["create", "read"],
    });
    const quote = await signed<
      { id: string; debitAmount: typeof asset & { value: string } }
    >(payer + "/quotes", {
      walletAddress,
      receiver: incoming.id,
      method: "ilp",
    }, quotes.access_token.value);
    if (
      quote.debitAmount.value !== "1000000000" ||
      quote.debitAmount.assetCode !== "USD" ||
      quote.debitAmount.assetScale !== 9
    ) throw new Error("Unexpected test quote");
    const pending = await signed<Pending>(payer + "/gnap", {
      client: origin + "/client",
      access_token: {
        access: [{
          type: "outgoing-payment",
          actions: ["create", "read"],
          identifier: walletAddress,
          limits: { receiver: incoming.id, debitAmount: quote.debitAmount },
        }],
      },
      interact: { start, ...(named && { spc: { origin } }) },
    });
    const resume = (body: object) =>
      signed<Token>(
        pending.continue.uri,
        body,
        pending.continue.access_token.value,
      );
    async function pay(body: object) {
      const authorization = await resume(body);
      if (!authorization.access_token) throw new Error("Waiting for approval");
      const outgoing = await signed<Payment>(payer + "/outgoing-payments", {
        walletAddress,
        quoteId: quote.id,
      }, authorization.access_token.value);
      for (let attempt = 0; attempt < 60; attempt++) {
        const received = await signed<Payment>(
          incoming.id,
          undefined,
          receive.access_token.value,
        );
        if (received.receivedAmount.value === price) {
          return received.receivedAmount.value;
        }
        if (
          (await signed<Payment>(
            outgoing.id,
            undefined,
            authorization.access_token.value,
          )).failed
        ) break;
        await delay(250);
      }
      throw new Error(
        "Payment not confirmed. Check the wallet before trying again.",
      );
    }
    return { interact: pending.interact, pay, resume };
  }

  const orders = new Map<string, Awaited<ReturnType<typeof prepare>>>();
  const server = await serve({
    hostname: "127.0.0.1",
    port: options.port,
    key: options.key,
    cert: options.cert,
  }, async (request) => {
    const url = new URL(request.url);
    if (url.origin !== origin) return new Response(null, { status: 403 });
    if (request.method === "GET") {
      if (url.pathname === "/client/jwks.json") {
        return Response.json({ keys: [jwk] });
      }
      if (url.pathname === "/client") {
        return Response.json({
          id: origin + "/client",
          publicName: "Dassie test shop",
          ...asset,
          resourceServer: origin,
          authServer: origin + "/auth",
        });
      }
      if (url.pathname === "/") {
        return new Response(
          await readFile(new URL("./spc_shop.html", import.meta.url), "utf8"),
          {
            headers: {
              "content-type": "text/html; charset=utf-8",
              "x-frame-options": "DENY",
            },
          },
        );
      }
      if (["/figtree.woff2", "/fraunces.woff2"].includes(url.pathname)) {
        return new Response(
          new Uint8Array(
            await readFile(
              new URL(
                "../../packages/ui/kopje/fonts" + url.pathname,
                import.meta.url,
              ),
            ),
          ),
          { headers: { "content-type": "font/woff2" } },
        );
      }
    }
    if (request.method !== "POST" || request.headers.get("origin") !== origin) {
      return new Response(null, { status: 403 });
    }
    try {
      if (url.pathname === "/order") {
        const id = randomUUID();
        const order = await prepare();
        orders.set(id, order);
        setTimeout(() => orders.delete(id), 600000).unref();
        return Response.json({ id, ...order.interact });
      }
      const id = url.pathname.slice(1);
      const order = orders.get(id);
      if (order) {
        const { spc } = await request.json();
        await order.pay(spc ? { spc } : {});
        orders.delete(id);
        return Response.json({ paid: true });
      }
    } catch (error) {
      return Response.json({
        error: error instanceof Error ? error.message : "Payment failed",
      }, { status: 400 });
    }
    return new Response(null, { status: 404 });
  });
  origin = "https://localhost:" + server.addr.port;
  return {
    origin,
    prepare,
    async close() {
      await server.shutdown();
      await dispatcher.close();
    },
  };
}

if (import.meta.main) {
  const pem = (file: string) =>
    readFile("local/dev/tls/" + file + ".pem", "utf8");
  const local = await shop({
    port: 10102,
    ca: await pem("ca"),
    cert: await pem("localhost"),
    key: await pem("localhost-key"),
    payer: "https://d1.localhost:5001",
    payee: "https://d2.localhost:5002",
  });
  process.stdout.write(local.origin + "\n");
}
