/**
 * The answers index.html asked for before the app's code had loaded: the account, and Home's list or the project in the
 * address. A browser asks one computer six things at once, so the list used to wait for the code, then behind what
 * the whole screen asks. Each is taken once, by the first who asks for it, and only as the page starts. One that
 * isn't a good answer (nobody signed in yet, the server still starting) is asked for again.
 */
const START_MS = 10_000;

export function early(path: string, ask: () => Promise<Response>): Promise<Response> {
  const asked = (globalThis as { editEarly?: Map<string, Promise<Response>> }).editEarly;
  const answer = asked?.get(path);
  asked?.delete(path);
  if (answer === undefined || performance.now() > START_MS) return ask();
  return answer.then((one) => (one.ok ? one : ask()), ask);
}
