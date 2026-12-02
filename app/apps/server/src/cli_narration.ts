// `edit project`'s narration lines (#45): which voice spoke each cut-in's take, against the channel's voice now
// (take_voice.ts is the server's side). One line when every take is the same voice; else the cut-ins of each, and
// those not in the channel's voice called out with their fix.

import { api } from "./cli_client.ts";

/** The server's answer (take_voice.ts `routes`). */
export interface Narration {
  channel_voice: { id: string; name: string } | null;
  cut_ins: { cut_in: number; text: string; media: string | null; voice: string; spoken_by: { voice_id: string; voice_name?: string } | null; mismatch: boolean }[];
}

export function narrationOf(id: string): Promise<Narration> {
  return api<Narration>("GET", `/api/host/projects/${encodeURIComponent(id)}/narration`);
}

/** "1–3, 5". */
function numbers(list: number[]): string {
  const runs: string[] = [];
  for (let at = 0; at < list.length; ) {
    let end = at;
    while (end + 1 < list.length && list[end + 1] === list[end]! + 1) end++;
    runs.push(end === at ? `${list[at]}` : `${list[at]}–${list[end]}`);
    at = end + 1;
  }
  return runs.join(", ");
}

export function narrationLines(narration: Narration): string[] {
  const voiced = narration.cut_ins.filter((row) => row.media !== null);
  if (voiced.length === 0) return [];
  const channel = narration.channel_voice;
  const whose = (row: Narration["cut_ins"][number]) => (row.spoken_by === null ? row.voice : (row.spoken_by.voice_name ?? row.spoken_by.voice_id));
  const groups = new Map<string, { numbers: number[]; mismatch: boolean }>();
  for (const row of voiced) {
    const name = whose(row);
    const group = groups.get(name) ?? { numbers: [], mismatch: row.mismatch };
    group.numbers.push(row.cut_in);
    groups.set(name, group);
  }
  const said = (name: string, group: { mismatch: boolean }) =>
    group.mismatch ? `${name} (not the channel's voice, ${channel!.name}: revoice_cut_in speaks them again)` : channel !== null && name === channel.name ? `${name} (the channel's)` : name;
  if (groups.size === 1) {
    const [name, group] = [...groups][0]!;
    return [`Narration: ${voiced.length} cut-in${voiced.length === 1 ? "" : "s"}, ${voiced.length === 1 ? "" : "all "}${said(name, group)}`];
  }
  return ["Narration:", ...[...groups].map(([name, group]) => `  ${said(name, group)}: cut-in${group.numbers.length === 1 ? "" : "s"} ${numbers(group.numbers)}`)];
}
