// JSON-RPC for the tools attached to one Ideas, Thumbnail or Script session.
// During initialization, offer the default protocol version when the client
// leaves it out or requests one these tools do not support.
// Each workspace supplies its own tools and errors. The public MCP server owns
// external client sessions and runs its batches in order.
import { empty, json } from "../http/errors.ts";
import { readJson, type RouteContext } from "../http/router.ts";

const DEFAULT_PROTOCOL_VERSION = "2025-06-18";
const PROTOCOL_VERSIONS = ["2024-11-05", "2025-03-26", DEFAULT_PROTOCOL_VERSION];

type Server = "Ideas" | "Thumbnails" | "Writer";
type ToolResult = { content: unknown[]; isError?: boolean };
type Session = {
  tools(): unknown[];
  call(name: string, args: Record<string, unknown>): ToolResult | Promise<ToolResult>;
};

export async function answerScoped(
  message: unknown,
  server: Server,
  ended: string,
  session: Session | undefined,
): Promise<unknown> {
  if (typeof message !== "object" || message === null) return null;
  const { id, method, params } = message as { id?: unknown; method?: unknown; params?: Record<string, unknown> };
  const reply = (result: unknown) => ({ jsonrpc: "2.0", id, result });
  const failure = (code: number, message: string) => ({ jsonrpc: "2.0", id, error: { code, message } });

  switch (method) {
    case "initialize": {
      const requested = params?.protocolVersion;
      return reply({
        protocolVersion: typeof requested === "string" && PROTOCOL_VERSIONS.includes(requested) ? requested : DEFAULT_PROTOCOL_VERSION,
        capabilities: { tools: {} },
        serverInfo: { name: server.toLowerCase(), version: "1" },
      });
    }
    case "ping":
      return reply({});
    case "tools/list":
      return session === undefined ? failure(-32001, ended) : reply({ tools: session.tools() });
    case "tools/call": {
      if (session === undefined) return id === undefined ? null : failure(-32001, ended);
      const name = typeof params?.name === "string" ? params.name : "";
      const args = typeof params?.arguments === "object" && params.arguments !== null ? (params.arguments as Record<string, unknown>) : {};
      return reply(await session.call(name, args));
    }
    default:
      return id === undefined ? null : failure(-32601, `${server} has no method ${String(method)}.`);
  }
}

export const textResult = ([text, isError]: [string, boolean]) => ({ content: [{ type: "text", text }], isError });

export async function scopedRequest<App>(
  context: RouteContext<App>,
  answerTo: (token: string, message: unknown, app: App) => Promise<unknown>,
): Promise<Response> {
  const body = await readJson<unknown>(context);
  const token = context.params.token ?? "";
  const answers = (await Promise.all((Array.isArray(body) ? body : [body]).map((message) => answerTo(token, message, context.app)))).filter((one) => one !== null);
  return answers.length === 0 ? empty(202) : json(Array.isArray(body) ? answers : answers[0]);
}
