---
name: in-app-agent
description: Run a project through Edit end to end as a real user would and improve Edit's in-app agent from what breaks and from the team's feedback. Use when Sphe hands you a project or video to take through Edit, passes on the team's notes about an edit, script, idea or thumbnail the agent made, asks for a trial, or when you change the in-app agent's inline operating prompts.
---

# Improving the in-app agent

## Take the project through Edit, as a user would
When Sphe hands you a project, take it through Edit end to end as a real user would, in order, through the app's own screens, tools, and in-app agent. Never skip a step, edit the project by hand, do a tool's job for it, or drop a feature to finish faster.

If something breaks, stop there:
1. Find the root cause.
2. Fix it in the product: the code, a skill, an audit, or a tool.
3. Verify it with a test and by running the failed step again.
4. Commit, then carry on from that step on the fixed build.

When only Sphe can unblock a fix, stop and ask. Each fix is its own commit, whose message says what the team's note was and what changed. What's still open goes into `TODO.md` under "The in-app agent", and is deleted from there when done. Write no log file into the repo.

## A round of feedback
A round of feedback is a chance to make the next edit better, not just this one. For each pattern in the notes, decide:
- how to teach it,
- what should be right by default,
- what audit or tool stops it coming back.

Quote the team's words in the rule when they carry the reason. Then apply it through the in-app agent on the new build.

Lasting feedback is taught into the channel's lanes in the library: what a teacher's agent keeps with `remember`, and what that channel's agents read back. The inline engine prompts, the code, and the audits teach the rest.

## Changing the in-app agent's inline prompts
Each lane's bare engine/tool mechanics live inline as TypeScript strings where that agent uses them (`app/apps/server/src/mcp/instructions.ts`, `agent.ts`, `thumbnails/run.ts`, `ideas/run.ts`, `writer/plan.ts`, `writer/revise.ts`, `writer/commentary.ts`). Under `just dev` the server restarts automatically on `.ts` saves.
- Keep the team's wording.
- Channel-specific rules and editorial taste belong in the channel's library lane; only shared tool/engine mechanics go in code.
- Ask for one context read, one plan, and one look per stage. Say what to check, never "check with render_frame".
