// Check the actual source with Edit's team account immediately before
// retiring footage. Cache only in this sweep. A missing key, expired grant,
// quota error, changed file, unsupported host or network failure means keep.
import { linkOf, RECOVERY_CHECKS } from "./db/ports/footage-plan";
import { docsToken } from "./docs";
import type { JobsEnv } from "./jobs";
import type { ChannelsEnv } from "./channels";
import type { FileStore } from "./db/port-kit";

interface Available {
  size?: number;
  modifiedAt?: number;
  sha256?: string;
}

export function recoveryCheck(env: JobsEnv & ChannelsEnv): NonNullable<FileStore["canRestore"]> {
  const answers = new Map<string, Promise<Available | null>>();
  let token: Promise<string> | undefined;
  async function check(source: string): Promise<Available | null> {
    const [scheme, id] = source.split(":");
    if (scheme === "drive" && id && /^[A-Za-z0-9_-]{10,200}$/.test(id)) {
      token ??= docsToken(env);
      const fields = "id,size,modifiedTime,sha256Checksum,trashed,capabilities(canDownload)";
      const url = `https://www.googleapis.com/drive/v3/files/${id}?supportsAllDrives=true`;
      const headers = { authorization: `Bearer ${await token}` };
      const response = await fetch(`${url}&fields=${fields}`, {
        headers,
        signal: AbortSignal.timeout(15_000),
      });
      if (!response.ok) return null;
      const file = await response.json() as { id: string; size: string; modifiedTime: string; sha256Checksum?: string; trashed: boolean; capabilities?: { canDownload: boolean } };
      const size = Number(file.size);
      const modifiedAt = Date.parse(file.modifiedTime);
      if (file.id !== id || file.trashed !== false || !file.capabilities?.canDownload || !(Number.isSafeInteger(size) && size > 0) || !Number.isFinite(modifiedAt)) return null;
      // Drive can still refuse a download because of quota or file policy.
      // Read one byte with the restore account. Never buffer an entire video.
      const sample = await fetch(`${url}&alt=media`, {
        headers: { ...headers, range: "bytes=0-0" },
        redirect: "error",
        signal: AbortSignal.timeout(15_000),
      });
      if (sample.status !== 206 || sample.headers.get("content-range") !== `bytes 0-0/${size}` || sample.headers.get("content-length") !== "1") {
        await sample.body?.cancel();
        return null;
      }
      if ((await sample.arrayBuffer()).byteLength !== 1) return null;
      return { size, modifiedAt, sha256: file.sha256Checksum };
    }
    if (scheme === "youtube" && id && /^[\w-]{11}$/.test(id) && env.YOUTUBE_API_KEY) {
      const query = new URLSearchParams({ part: "status,contentDetails", id, key: env.YOUTUBE_API_KEY });
      const response = await fetch(`https://www.googleapis.com/youtube/v3/videos?${query}`, { signal: AbortSignal.timeout(15_000) });
      if (!response.ok) return null;
      const { items } = await response.json() as { items?: { id: string; status?: { uploadStatus: string; privacyStatus: string }; contentDetails?: { regionRestriction?: unknown; contentRating?: { ytRating?: string } } }[] };
      const video = items?.[0];
      if (video?.id !== id || video.status?.uploadStatus !== "processed" || !["public", "unlisted"].includes(video.status.privacyStatus)
        || !video.contentDetails || video.contentDetails.regionRestriction || video.contentDetails.contentRating?.ytRating) return null;
      return {};
    }
    return null;
  }
  return async (source, size, savedAt, sha256) => {
    if (!linkOf(source) || !Number.isFinite(savedAt) || savedAt <= 0) return false;
    const base = source.split("#")[0]!;
    // Bound both subrequests and memory on a backlog. The callers start each
    // day where the last one stopped (footage-plan.ts `rotated`).
    if (!answers.has(base) && answers.size >= RECOVERY_CHECKS) return false;
    const result = answers.get(base) ?? check(base).catch(() => null);
    answers.set(base, result);
    const found = await result;
    return found !== null && (!sha256 || found.sha256 === sha256)
      && (found.modifiedAt === undefined || found.modifiedAt <= savedAt)
      && (!size || found.size === undefined || found.size === size);
  };
}
