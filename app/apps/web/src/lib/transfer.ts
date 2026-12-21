// One client file straight through the selected tunnel. Small and local uploads use
// the existing endpoint. Only a PUT at a known offset can be retried safely. A lost
// reply to the final import must never create another copy or kick off more work.

import { postFile, UploadError } from "./chatFiles";
import { machineFetch, selected, type Machine } from "./devices";

const PART = 8 * 1024 * 1024;
const BINARY = { "content-type": "application/octet-stream" };

function pause(ms: number, signal: AbortSignal) {
  return new Promise<void>((resolve, reject) => {
    signal.throwIfAborted();
    const timer = setTimeout(() => {
      signal.removeEventListener("abort", abort);
      resolve();
    }, ms);
    function abort() {
      clearTimeout(timer);
      reject(signal.reason);
    }
    signal.addEventListener("abort", abort, { once: true });
  });
}

async function part(url: string, slice: Blob, progress: (n: number) => void, signal: AbortSignal, machine: Machine) {
  for (let attempt = 0; ; attempt++) {
    try {
      return await postFile(url, slice, progress, signal, BINARY, machine, "PUT") as { next: number };
    } catch (error) {
      if (!(error instanceof UploadError) || attempt >= 3 || (error.status > 0 && error.status < 500 && error.status !== 429)) throw error;
      await pause(1000 * 2 ** attempt, signal);
    }
  }
}

export async function transferFile(
  root: string, query: URLSearchParams, file: File, progress: (loaded: number) => void, signal: AbortSignal, machine: Machine = selected,
) {
  const finish = root + "/upload?" + query;
  const direct = () => postFile(finish, file, progress, signal, BINARY, machine);
  if (machine === null || file.size <= PART) return direct();
  const result = await machineFetch(root + "/uploads", {
    method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ size: file.size }), signal,
  }, machine);
  // Older computers can still take a single request below the tunnel's request limit.
  if (result.status === 404 || result.status === 405) {
    if (file.size <= 90 * 1024 * 1024) return direct();
    throw new Error("Update Edit on the selected computer to send files larger than 90 MB.");
  }
  const body = await result.json().catch(() => null);
  if (!result.ok) throw new Error(body?.error || "Couldn’t start sending the file.");
  const { transfer, chunk } = body ?? {};
  if (typeof transfer !== "string" || !/^[a-f0-9]{32}$/u.test(transfer) || !Number.isInteger(chunk) || chunk < 1 || chunk > PART) {
    throw new Error("The computer didn’t start the transfer.");
  }
  const url = root + "/uploads/" + transfer;
  try {
    let shown = 0;
    for (let offset = 0; offset < file.size; offset += chunk) {
      const end = Math.min(file.size, offset + chunk);
      const receipt = await part(url + "?offset=" + offset, file.slice(offset, end), (n) => {
        shown = Math.max(shown, offset + n);
        progress(shown);
      }, signal, machine);
      if (receipt?.next !== end) throw new Error("The computer didn’t confirm the upload.");
    }
    // The import runs in the background on that computer: converting can outlast the
    // proxy's read timeout. Finishing again follows the same job, so a lost reply is retried.
    let landing: unknown;
    for (let attempt = 0; ; attempt++) {
      try {
        landing = await postFile(finish + "&transfer=" + transfer + "&background=true", new Blob(), () => {}, signal, BINARY, machine);
        break;
      } catch (error) {
        if (!(error instanceof UploadError) || attempt >= 3 || (error.status > 0 && error.status < 500 && error.status !== 429)) throw error;
        await pause(1000 * 2 ** attempt, signal);
      }
    }
    const job = (landing as { job?: unknown } | null)?.job;
    // An older computer answers with the import itself.
    return typeof job === "string" ? await follow(url, signal, machine) : landing;
  } catch (error) {
    void machineFetch(url, { method: "DELETE", signal: AbortSignal.timeout(5000) }, machine).catch(() => {});
    throw error;
  }
}

/** Waits for a transfer's background import: its answer, or its refusal. Ends when the computer answers, refuses, or the signal aborts. */
async function follow(url: string, signal: AbortSignal, machine: Machine) {
  let misses = 0;
  for (;;) {
    let response: Response;
    try {
      response = await machineFetch(url, { signal }, machine);
    } catch (error) {
      signal.throwIfAborted();
      // The tunnel can drop for a moment while the import goes on.
      if (++misses > 30) throw error;
      await pause(2000, signal);
      continue;
    }
    if (response.status === 202 || response.status >= 500) {
      if (response.status >= 500 && ++misses > 30) throw new Error("The computer stopped answering about the import.");
      await pause(1000, signal);
      continue;
    }
    const body = await response.json().catch(() => null);
    if (!response.ok) throw new Error(body?.error || "The computer couldn’t import the file.");
    return body;
  }
}
