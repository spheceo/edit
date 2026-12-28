import { afterEach, expect, it, vi } from "vitest";
import { openartRoute, openartToken, type OpenArtEnv } from "../../../relay/src/openart";

/** BUDGET's instances, each its own storage, answering /openart as the Durable Object does. */
function budget(env: () => OpenArtEnv) {
  const instances = new Map<string, Map<string, unknown>>();
  return {
    instances,
    idFromName: (name: string) => name,
    get: (id: unknown) => ({
      fetch: (request: Request) => {
        const name = String(id);
        if (!instances.has(name)) instances.set(name, new Map());
        const kept = instances.get(name)!;
        return openartToken(request, { get: async <T>(key: string) => kept.get(key) as T | undefined, put: async (key, value) => void kept.set(key, value) }, env());
      },
    }),
  };
}

afterEach(() => vi.unstubAllGlobals());

it("counts the UTF-8 bytes of an OpenArt request before asking for a token", async () => {
  const upstream = vi.fn(async () => new Response("unexpected upstream", { status: 500 }));
  vi.stubGlobal("fetch", upstream);
  const env = { OPENART_CLIENT_ID: "one", OPENART_REFRESH_TOKEN: "r1" } as OpenArtEnv;
  const url = new URL("https://relay/v1/openart/mcp");
  const request = new Request(url, { method: "POST", body: JSON.stringify({ note: "🌎".repeat(512 * 1024) }) });
  expect((await openartRoute(request, url, env)).status).toBe(413);
  expect(upstream).not.toHaveBeenCalled();
});

it("serves each of the team's OpenArt accounts with its own sign-in, renewed apart", async () => {
  const renewedWith: string[] = [];
  const bearers: string[] = [];
  vi.stubGlobal("fetch", async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    if (url.endsWith("/.well-known/oauth-authorization-server")) return Response.json({ token_endpoint: "https://openart.ai/token" });
    if (url === "https://openart.ai/token") {
      const body = new URLSearchParams(String(init?.body));
      renewedWith.push(`${body.get("client_id")}:${body.get("refresh_token")}`);
      return Response.json({ access_token: `access-${body.get("client_id")}`, refresh_token: `next-${body.get("client_id")}`, expires_in: 3600 });
    }
    if (url === "https://mcp.openart.ai/mcp") {
      bearers.push(new Headers(init?.headers).get("authorization") ?? "");
      return Response.json({ jsonrpc: "2.0", id: 1, result: {} });
    }
    throw new Error(`unexpected fetch ${url}`);
  });
  let env: OpenArtEnv;
  const store = budget(() => env);
  env = { OPENART_CLIENT_ID: "one", OPENART_REFRESH_TOKEN: "r1", OPENART_ACCOUNT: "mamagi-openart-1", OPENART_2_CLIENT_ID: "two", OPENART_2_REFRESH_TOKEN: "r2", OPENART_2_ACCOUNT: "mamagi-openart-2", BUDGET: store } as OpenArtEnv;
  const post = (path: string) => openartRoute(new Request(`https://relay${path}`, { method: "POST", body: "{}" }), new URL(`https://relay${path}`), env);

  expect((await post("/v1/openart/mcp")).status).toBe(200);
  expect((await post("/v1/openart/2/mcp")).status).toBe(200);
  expect(bearers).toEqual(["Bearer access-one", "Bearer access-two"]);
  expect(renewedWith).toEqual(["one:r1", "two:r2"]);
  // Account 1 keeps the instance it always had, so its live sign-in survives the change.
  expect([...store.instances.keys()].sort()).toEqual(["openart", "openart-2"]);

  const label = async (path: string) => (await (await openartRoute(new Request(`https://relay${path}`), new URL(`https://relay${path}`), env)).json()) as { account?: string; error?: string };
  expect(await label("/v1/openart/account")).toEqual({ account: "mamagi-openart-1" });
  expect(await label("/v1/openart/2/account")).toEqual({ account: "mamagi-openart-2" });
  const third = await post("/v1/openart/3/mcp");
  expect(third.status).toBe(503);
  expect(((await third.json()) as { error: string }).error).toContain("account 3 isn't connected");
  expect((await post("/v1/openart/2/nothing")).status).toBe(404);
});
