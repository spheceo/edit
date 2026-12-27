// One request per action, including after a dropped connection. An HTML restart page
// is never a successful chat send. Keep fetch's TypeError for callers tracking a live job.
import { machineFetch, type Machine } from "./devices";

export async function http<T>(path: string, init?: RequestInit, machine?: Machine): Promise<T> {
  const response = await machineFetch(path, init, machine);
  if (response.status === 204) return undefined as T;
  const text = await response.text();
  let body: unknown;
  try {
    body = text ? JSON.parse(text) : undefined;
  } catch {
    if (!response.ok && !text.trimStart().startsWith("<")) throw new Error(text);
    throw new Error(`Edit didn't answer (${response.status}). It may be restarting. Try again in a moment.`);
  }
  if (!response.ok) {
    const said = (body as { error?: unknown } | null)?.error;
    throw new Error(typeof said === "string" && said ? said : `Edit didn't answer (${response.status}). Try again in a moment.`);
  }
  return body as T;
}

export const json = (body: unknown, method = "POST"): RequestInit => ({
  method,
  headers: { "content-type": "application/json" },
  body: JSON.stringify(body),
});

export const call = <T>(method: string, path: string, body?: unknown, machine?: Machine) =>
  http<T>(path, body === undefined ? { method } : json(body, method), machine);

export const working = ({ run }: { run: { state: string } | null }) => run?.state === "running" || run?.state === "queued";
