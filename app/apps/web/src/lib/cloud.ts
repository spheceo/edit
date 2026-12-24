// Cloud projects (apps/server/src/cloud_projects.ts): projects kept in the
// team's cloud so a teammate can carry on where someone stopped; one machine
// edits a project at a time (it holds the lock, everyone else is read-only).

import { request } from "./api";
import type { Creator, Style } from "./types";

/** A project's cloud state on this machine. */
export interface CloudStatus {
  /** A cloud project (false: only on this machine). */
  cloud: boolean;
  /** Cloud is on here. */
  on: boolean;
  lock?: "unknown" | "provisional" | "held" | "elsewhere";
  /** Whether this computer may change it now: the server's one answer (cloud_projects `writable`). */
  writable?: boolean;
  /** Who's editing it, when it's someone else. */
  holder?: string | null;
  sync?: "off" | "synced" | "pending" | "syncing" | "offline" | "readonly" | "error";
  rev?: number;
  dirty?: boolean;
  message?: string | null;
  /** This page's own: the edit is shown as it is here while the team's cloud is asked whether someone else has it. */
  asking?: true;
  /** Files the edit uses that are neither on this machine nor in the cloud, in a sentence naming them. */
  missing?: string | null;
}

/** A project in the cloud, as listed (no body). */
export interface CloudProject {
  id: string;
  name: string;
  rev: number;
  updated_ms: number;
  updated_by: string;
  /** Its last commit was this computer's (absent from an older server: taken as not). */
  updated_here?: boolean;
  summary: {
    style?: Style;
    durationFrames?: number;
    clips?: number;
    media?: number;
    cloudMedia?: number;
    fps?: number;
    width?: number;
    height?: number;
    subtitles?: boolean;
    /** A test project (dev_projects.ts): hidden on Home unless `shown`. */
    dev?: boolean;
    /** A test project brought forth: on Home, marked Test. */
    shown?: boolean;
    /** Its note, left from Home's ⋯. */
    note?: string;
    /** The channel it's for: Home's filter. */
    channel?: string;
  } | null;
  /** Who started it (the relay records them from their sign-in); null for projects from before. */
  created_by?: Creator | null;
  /** Who's editing it now (a live lock), if anyone. */
  holder: string | null;
  /** This machine holds its lock. */
  here: boolean;
  /** It's on this machine too. */
  local: boolean;
}

export interface CloudList {
  on: boolean;
  holder?: string;
  projects?: CloudProject[];
  statuses?: Record<string, CloudStatus>;
  offline?: boolean;
  error?: string;
}

/**
 * An edit here opens at once, read-only for the moment it takes the cloud to say who has it (2.6 s at the median, 5.7
 * at p90, December: all of it was a loader). A newer version of a teammate's comes in as any change does.
 */
export const ASKING: CloudStatus = { cloud: true, on: true, lock: "unknown", writable: false, asking: true };

export const cloudApi = {
  projects: () => request<CloudList>("GET", "/api/cloud/projects"),
  status: (id: string) => request<CloudStatus>("GET", `/api/projects/${id}/cloud`),
  /** The editor opened it: a cloud-only project is downloaded, the lock asked for. */
  open: (id: string, client: string, heartbeat = false) =>
    request<CloudStatus>("POST", `/api/projects/${id}/cloud/open`, { client, heartbeat }),
  close: (id: string, client: string) => request<{ ok: boolean }>("POST", `/api/projects/${id}/cloud/close`, { client }),
  takeOver: (id: string) => request<CloudStatus>("POST", `/api/projects/${id}/cloud/takeover`),
};

/** Someone else is editing it: read-only here (the server's answer, `writable`; its lock for a server from before it said). */
export const readOnly = (status: CloudStatus | null | undefined) => (status?.writable !== undefined ? !status.writable : status?.lock === "elsewhere");

/** What the top bar says about a project's sync, or null when there's nothing to say. */
export function syncLabel(status: CloudStatus | null | undefined): { text: string; tone: "ok" | "busy" | "warn" | "bad" } | null {
  if (!status?.cloud || !status.on) return null;
  if (status.missing && (status.sync === "synced" || status.sync === "pending" || status.sync === "syncing")) {
    return { text: "Files missing", tone: "bad" };
  }
  switch (status.sync) {
    case "synced":
      return { text: "Saved to cloud", tone: "ok" };
    case "pending":
    case "syncing":
      return { text: "Syncing…", tone: "busy" };
    case "offline":
      return { text: "Offline · will sync", tone: "warn" };
    case "readonly":
      return { text: "Read-only", tone: "warn" };
    case "error":
      return { text: "Sync problem", tone: "bad" };
    default:
      return null;
  }
}
