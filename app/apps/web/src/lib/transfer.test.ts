import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { postFile, UploadError } from "./chatFiles";
import { transferFile } from "./transfer";

vi.mock("./chatFiles", async (original) => ({
  ...(await original<typeof import("./chatFiles")>()), postFile: vi.fn(),
}));

const root = "/api/projects/p";
const machine = "macmini-123";
const target = "/api/devices/" + machine + root;
const chunk = 8 * 1024 * 1024;
const key = "1".repeat(32);
const file = new File([new Uint8Array(chunk), "tail"], "footage.mp4");
const params = new URLSearchParams({ name: file.name, size: String(file.size) });
const xhr = vi.mocked(postFile);
const request = vi.fn<typeof fetch>();

beforeEach(() => {
  vi.useFakeTimers();
  vi.stubGlobal("fetch", request);
  request.mockResolvedValueOnce(Response.json({ transfer: key, chunk }));
});
afterEach(() => {
  vi.resetAllMocks();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

describe("files on the client", () => {
  it("sends a small image directly and leaves local large uploads alone", async () => {
    const image = new File(["pixels"], "image.png");
    const signal = new AbortController().signal;
    const progress = vi.fn();
    await transferFile(root, new URLSearchParams({ name: image.name }), image, progress, signal, machine);
    await transferFile(root, params, file, progress, signal, null);
    expect(request).not.toHaveBeenCalled();
    expect(xhr.mock.calls[0][1]).toBe(image);
    expect(xhr.mock.calls[0][5]).toBe(machine);
    expect(xhr.mock.calls[1][1]).toBe(file);
    expect(xhr.mock.calls[1][5]).toBeNull();
  });

  it("retries a lost reply at its original offset, keeps progress and imports once", async () => {
    const progress: number[] = [];
    xhr.mockImplementationOnce(async (_, part, report) => {
      report(part.size);
      throw new UploadError("lost response", 502);
    }).mockImplementationOnce(async (_, part, report) => {
      report(1);
      return { next: part.size };
    }).mockResolvedValueOnce({ next: file.size }).mockResolvedValueOnce({ added: ["clip"] });
    const sent = transferFile(root, params, file, (n) => progress.push(n), new AbortController().signal, machine);
    await vi.advanceTimersByTimeAsync(1100);
    expect(await sent).toEqual({ added: ["clip"] });
    expect(request).toHaveBeenCalledTimes(1);
    expect(request.mock.calls[0][0]).toBe(target + "/uploads");
    expect(progress).toEqual([chunk, chunk]);
    const endpoint = root + "/uploads/" + key;
    expect(xhr.mock.calls.map(([url, blob, , , , on, method]) => [url, blob.size, on, method])).toEqual([
      [endpoint + "?offset=0", chunk, machine, "PUT"],
      [endpoint + "?offset=0", chunk, machine, "PUT"],
      [endpoint + "?offset=" + chunk, 4, machine, "PUT"],
      [root + "/upload?" + params + "&transfer=" + key + "&background=true", 0, machine, undefined],
    ]);
    expect(await xhr.mock.calls[2][1].text()).toBe("tail");
  });

  it("aborts the same transfer on a bad receipt without ever submitting the import", async () => {
    request.mockResolvedValueOnce(new Response(null, { status: 204 }));
    xhr.mockResolvedValueOnce({ next: 1 });
    await expect(transferFile(root, params, file, vi.fn(), new AbortController().signal, machine)).rejects.toThrow("confirm");
    expect(xhr).toHaveBeenCalledOnce();
    expect(request.mock.calls[1][0]).toBe(target + "/uploads/" + key);
    expect(request.mock.calls[1][1]?.method).toBe("DELETE");
  });

  it("uses one direct upload on old computers only when the file fits", async () => {
    request.mockReset().mockImplementation(async () => new Response(null, { status: 404 }));
    const signal = new AbortController().signal;
    await transferFile(root, params, file, vi.fn(), signal, machine);
    expect(xhr.mock.calls[0][1]).toBe(file);
    const tooBig = new File([], "large.mov");
    Object.defineProperty(tooBig, "size", { value: 91 * 1024 * 1024 });
    await expect(transferFile(root, params, tooBig, vi.fn(), signal, machine)).rejects.toThrow("Update Edit");
    expect(xhr).toHaveBeenCalledOnce();
  });

  it("asks again for a lost final reply and follows the one background import to its answer", async () => {
    xhr.mockResolvedValueOnce({ next: chunk }).mockResolvedValueOnce({ next: file.size })
      .mockRejectedValueOnce(new UploadError("Connection lost.", 0))
      .mockResolvedValueOnce({ job: key });
    request.mockResolvedValueOnce(Response.json({ job: key }, { status: 202 }))
      .mockResolvedValueOnce(Response.json({ rev: 2, added: ["clip"], project: null }));
    const sent = transferFile(root, params, file, vi.fn(), new AbortController().signal, machine);
    await vi.advanceTimersByTimeAsync(3000);
    expect(await sent).toEqual({ rev: 2, added: ["clip"], project: null });
    expect(xhr.mock.calls.filter(([path]) => path.includes("/upload?"))).toHaveLength(2);
    expect(request.mock.calls.slice(1).map(([url, init]) => [url, init?.method])).toEqual([
      [target + "/uploads/" + key, undefined],
      [target + "/uploads/" + key, undefined],
    ]);
  });

  it("reports the background import's refusal", async () => {
    xhr.mockResolvedValueOnce({ next: chunk }).mockResolvedValueOnce({ next: file.size }).mockResolvedValueOnce({ job: key });
    request.mockResolvedValueOnce(Response.json({ error: "unreadable video" }, { status: 400 }));
    await expect(transferFile(root, params, file, vi.fn(), new AbortController().signal, machine)).rejects.toThrow("unreadable video");
  });
});
