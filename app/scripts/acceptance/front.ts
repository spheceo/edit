/**
 * The server as the window sees it: everything passed through, but /api/account says sign-in isn't needed, as
 * pageChecks tells Chrome. The window can't be told that itself, so since signing in became required it stopped at
 * the sign-in screen and its player never opened (Nov 21: native=false, 0 draws).
 */
export function signedInFront(API: string, hook?: (request: Request) => Promise<Response>) {
  type Pipe = { upstream: WebSocket; held: (string | ArrayBuffer | Uint8Array)[] };
  const server = Bun.serve<Pipe, object>({
    port: 0,
    hostname: "127.0.0.1",
    // The window's long polls (/api/window/next) wait longer than Bun's 10 s.
    idleTimeout: 0,
    async fetch(request, front) {
      const url = new URL(request.url);
      if (hook && url.pathname === "/bench") return hook(request);
      const to = `${API}${url.pathname}${url.search}`;
      if (request.headers.get("upgrade")?.toLowerCase() === "websocket") {
        const upstream = new WebSocket(to.replace(/^http/, "ws"), { headers: { origin: API, cookie: request.headers.get("cookie") ?? "" } });
        upstream.binaryType = "arraybuffer";
        return front.upgrade(request, { data: { upstream, held: [] } }) ? undefined : new Response("no upgrade", { status: 400 });
      }
      const headers = new Headers(request.headers);
      headers.set("host", new URL(API).host);
      // Bun's fetch unpacks a compressed answer but keeps its content-encoding, which the window would unpack again.
      headers.set("accept-encoding", "identity");
      if (headers.has("origin")) headers.set("origin", API);
      const answer = await fetch(to, { method: request.method, headers, body: request.body, redirect: "manual" });
      if (url.pathname !== "/api/account" || !answer.ok) return answer;
      const account = await answer.json();
      account.required = false;
      return Response.json(account);
    },
    websocket: {
      open(socket) {
        const { upstream, held } = socket.data;
        // The account comes this way too, whenever a sign-in starts or fails (store.ts's "account" event).
        upstream.onmessage = (event) => {
          if (typeof event.data === "string" && event.data.includes('"account"')) {
            const said = JSON.parse(event.data);
            if (said?.type === "account" && said.account) said.account.required = false;
            socket.send(JSON.stringify(said));
          } else socket.send(event.data);
        };
        upstream.onclose = () => socket.close();
        upstream.onopen = () => held.splice(0).forEach((one) => upstream.send(one));
      },
      message(socket, message) {
        const { upstream, held } = socket.data;
        if (upstream.readyState === WebSocket.OPEN) upstream.send(message);
        else held.push(message);
      },
      close(socket) {
        socket.data.upstream.close();
      },
    },
  });
  return { port: server.port!, stop: () => server.stop(true) };
}
