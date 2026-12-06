// @vitest-environment happy-dom
// The team's feed on the page (team.ts): a notice reads its list at once, and a poll slows to the reconciliation rate
// only while the server's ping says the feed is live.
import { afterEach, describe, expect, it, vi } from "vitest";
import { heardPing, heardTeam, RECONCILE_MS, teamDue, teamPoll } from "./team";

afterEach(() => {
  heardPing(null);
  vi.useRealTimers();
});

describe("the team's feed on the page", () => {
  it("polls at its old rate until a ping says the feed is live, then at the reconciliation rate, and reads at once on a notice", () => {
    vi.useFakeTimers();
    const read = vi.fn();
    const stop = teamPoll(["later"], 120_000, read);
    vi.advanceTimersByTime(120_000);
    expect(read).toHaveBeenCalledTimes(1);
    heardPing({ team: true });
    vi.advanceTimersByTime(4 * 120_000);
    expect(read).toHaveBeenCalledTimes(1);
    heardTeam(["projects"]);
    expect(read).toHaveBeenCalledTimes(1);
    heardTeam(["later"]);
    expect(read).toHaveBeenCalledTimes(2);
    vi.advanceTimersByTime(RECONCILE_MS);
    expect(read).toHaveBeenCalledTimes(3);
    // The socket to the server closed: no notices, so the old rate again.
    heardPing(null);
    vi.advanceTimersByTime(120_000);
    expect(read).toHaveBeenCalledTimes(4);
    stop();
    heardTeam(["later"]);
    expect(read).toHaveBeenCalledTimes(4);
  });

  it("a poll that doesn't slow keeps its rate with the feed live", () => {
    vi.useFakeTimers();
    heardPing({ team: true });
    const read = vi.fn();
    const stop = teamPoll(["ideas"], 60_000, read, false);
    vi.advanceTimersByTime(3 * 60_000);
    expect(read).toHaveBeenCalledTimes(3);
    stop();
  });

  it("a tick a little early still reads without the feed", () => {
    expect(teamDue(60_000, 1_000, 60_500)).toBe(true);
    heardPing({ team: true });
    expect(teamDue(60_000, 1_000, 60_500)).toBe(false);
    expect(teamDue(60_000, 0, RECONCILE_MS)).toBe(true);
  });
});
