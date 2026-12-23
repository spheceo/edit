import { explain, resetTime } from "@edit/types/problems";
import { describe, expect, it } from "vitest";

// Messages as the team's logs had them (Oct 28).
describe("explain", () => {
  it("says a daily allowance is used up, and when it comes back in local time", () => {
    const said = explain("transcription failed (429): Today's transcription allowance for this connection is used up; it resets at midnight UTC.");
    expect(said.title).toBe("Today's transcription allowance is used up");
    expect(said.fix).toContain(resetTime());
    expect(said.known).toBe(true);
    expect(explain("watch window failed: no Gemini model left today").title).toBe("Today's AI allowance is used up");
    expect(explain("Edit's shared voice budget for today is used up; it resets at midnight UTC.").title).toBe("Today's voice-over allowance is used up");
  });

  it("tells signing out of Edit from Claude's sign-in", () => {
    expect(explain("reviews:changes: Sign in to Edit (this relay answers signed-in people only). (401)").action).toBe("sign-in");
    expect(explain("Claude Code's sign-in on this Mac has expired or was signed out. Open Terminal, run `claude`, type /login and sign in, then send your message again.").action).toBe(
      "claude-sign-in",
    );
  });

  it("works out when an allowance resets in the person's own time", () => {
    // 22:30 UTC: the next midnight UTC is an hour and a half on.
    const now = new Date(Date.UTC(2026, 9, 28, 22, 30));
    const at = (hours: number) => new Date(now.getTime() + hours * 3600_000).toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
    expect(resetTime("UTC", now)).toBe(at(1.5));
    // California is UTC-7 in late October: its midnight is 07:00 UTC.
    expect(resetTime("America/Los_Angeles", now)).toBe(at(8.5));
  });

  it("keeps the original words for the log, never on screen", () => {
    const raw = "the cloud export stopped (exit 1): Traceback (most recent call last): File \"/app/export_v3.py\", line 88, in <module> RuntimeError: CUDA out of memory";
    const said = explain(raw, "export the video");
    expect(said.title).toBe("The cloud export didn't finish");
    expect(said.details).toBe(raw);
    expect(said.title.length).toBeLessThan(60);
  });

  it("says a Mac out of open files plainly instead of the generic fallback", () => {
    // Dec 21 on Mathias's Mac: an export's sound mix shown as "Something unexpected got in the way".
    const said = explain("the chunked export failed: ffmpeg: Too many open files (os error 24); then the whole export: ffmpeg: Too many open files (os error 24)", "export it");
    expect(said).toMatchObject({ title: "Your computer ran out of room for open files", known: true });
  });

  it("falls back to what was being done for anything technical it doesn't know", () => {
    const said = explain("downloading edit/originals/drive/1abc/x.mp4 (000): undefined is not an object", "open the footage");
    expect(said.title).toBe("Couldn't open the footage");
    expect(said.fix).toBe("Something unexpected got in the way. Try again in a moment.");
    expect(said.known).toBe(false);
  });

  it("shows a message already written for a person as it is", () => {
    expect(explain("Choose a voice first.").title).toBe("Choose a voice first.");
    expect(explain("text is empty", "save the caption")).toMatchObject({ title: "Couldn't save the caption", fix: "Text is empty." });
  });

  it("shows a longer plain line as written: its first sentence the title, the rest what to do", () => {
    // Nov 16 on the M4: shown as "Something went wrong / Something unexpected got in the way".
    const said = explain(
      "“Test Motion Graphics” was changed on another computer meanwhile, so that version is open. Your last changes are kept on this computer: ask the agent to bring them back.",
    );
    expect(said).toMatchObject({
      title: "“Test Motion Graphics” was changed on another computer meanwhile, so that version is open.",
      fix: "Your last changes are kept on this computer: ask the agent to bring them back.",
    });
    expect(explain("Update to v0.0.12 first. Then open it again.")).toMatchObject({ title: "Update to v0.0.12 first.", fix: "Then open it again." });
  });

  it("knows the download failures the import hits", () => {
    expect(explain("This Drive file isn't shared. Set it so anyone with the link can view.").title).toBe("That Google file isn't shared");
    expect(explain("Google Drive's download limit for this file is used up for today. Try later, or upload a copy.").title).toBe(
      "Google Drive won't share that file again today",
    );
    expect(explain("YouTube video abc couldn't be downloaded: Sign in to confirm your age. This video may be inappropriate for some users.").title).toBe(
      "That YouTube video is age-restricted",
    );
    expect(explain("YouTube video abc couldn't be downloaded: Sign in to confirm you're not a bot").title).toBe("YouTube is blocking downloads for now");
    const wanted = explain("YouTube only gives this video to a signed-in account. Turn on Sign-in from Chrome in Settings → YouTube.");
    expect(wanted.title).toBe("YouTube only gives that video to a signed-in account");
    expect(wanted.fix).toContain("Settings → YouTube");
    // Edit retried that itself: no Try again for the person.
    expect(explain("Download stopped ((56) The socket connection was closed). It resumes where it left off when you retry.").action).toBeUndefined();
    // Only after something they do: share it, then try again.
    expect(explain("This Drive file isn't shared. Set it so anyone with the link can view.").action).toBe("retry");
    expect(explain("write failed: ENOSPC: no space left on device").title).toBe("Your computer's disk is full");
  });

  // Nov 2, JJ's Exports: "Native encoder stalled" read "The download was cut off … Check your connection".
  it("tells an export's stalled encoder from a download cut off", () => {
    for (const message of ["Mom Secretly Has a Baby With Her Daughter's Boyfriend: Native encoder stalled", "Native sound encoder stalled", "Native encoder: The operation could not be completed"]) {
      expect(explain(message).title).toBe("The export's encoder stopped answering");
    }
    expect(explain("The download ended early. Retry to start it again.").title).toBe("The download was cut off");
    expect(explain("Download stopped ((28) Google Drive sent nothing for 60 s). It resumes where it left off when you retry.").title).toBe("The download was cut off");
  });

  it("names the reused script that can't be read, whole", () => {
    const said = explain("Couldn't read the reused script https://docs.google.com/document/d/1Abc/edit: Couldn't read that Google Doc. Share it so anyone with the link can view, then try again.");
    expect(said.title).toBe("A script linked in this one can't be read");
    expect(said.fix).toContain("Share https://docs.google.com/document/d/1Abc/edit so anyone");
  });

  it("says a refused Trello import as Edit's own", () => {
    expect(explain("Trello import refused").title).toBe("Edit can't read Trello cards right now");
  });

  it("doesn't take another service's limit for Claude's", () => {
    expect(explain("Google Drive answered 429: Rate Limit Exceeded").title).toBe("Google Drive is having trouble");
  });
});
