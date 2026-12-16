// What Edit lets an admin grant, published for accounts.spheceo.com (its plan's
// "Contract v2"): kinds of work, not infrastructure (the user: "this person can
// do subtitles, but they can't do editing"). Served at
// `GET /.well-known/spheceo-app.json`, public. Capability ids are forever:
// rename a label, never an id. Edit itself enforces them from the token's
// `perms`; the relay needs only `use`, except voice generation, which is paid
// and comes with editing (the user: "if someone has the permission to edit,
// say bodycam, they should get full perms around voice generation"): any
// `edit.*` capability. Ideas need `ideas.*` (ideas.ts).

/** apps/../assets/brand/edit-icon.svg, the app icon (a test keeps it the same file). */
export const ICON_SVG = `<svg xmlns="http://www.w3.org/2000/svg" width="1024" height="1024" viewBox="0 0 1024 1024">
<defs><filter id="s" x="-20%" y="-20%" width="140%" height="150%" color-interpolation-filters="sRGB"><feDropShadow dx="0" dy="10" stdDeviation="12" flood-color="#000" flood-opacity="0.3"/></filter></defs>
<g transform="translate(100 100) scale(0.8046875)">
<g filter="url(#s)"><path d="M1024.0 512.0L1023.8 652.2L1023.4 697.0L1022.6 729.4L1021.5 755.8L1020.0 778.3L1018.3 798.1L1016.2 815.9L1013.8 832.1L1011.1 846.9L1008.0 860.7L1004.6 873.4L1000.9 885.3L996.8 896.5L992.4 906.9L987.6 916.7L982.4 926.0L976.8 934.6L970.9 942.8L964.5 950.5L957.7 957.7L950.5 964.5L942.8 970.9L934.6 976.8L926.0 982.4L916.7 987.6L906.9 992.4L896.5 996.8L885.3 1000.9L873.4 1004.6L860.7 1008.0L846.9 1011.1L832.1 1013.8L815.9 1016.2L798.1 1018.3L778.3 1020.0L755.8 1021.5L729.4 1022.6L697.0 1023.4L652.2 1023.8L512.0 1024.0L371.8 1023.8L327.0 1023.4L294.6 1022.6L268.2 1021.5L245.7 1020.0L225.9 1018.3L208.1 1016.2L191.9 1013.8L177.1 1011.1L163.3 1008.0L150.6 1004.6L138.7 1000.9L127.5 996.8L117.1 992.4L107.3 987.6L98.0 982.4L89.4 976.8L81.2 970.9L73.5 964.5L66.3 957.7L59.5 950.5L53.1 942.8L47.2 934.6L41.6 926.0L36.4 916.7L31.6 906.9L27.2 896.5L23.1 885.3L19.4 873.4L16.0 860.7L12.9 846.9L10.2 832.1L7.8 815.9L5.7 798.1L4.0 778.3L2.5 755.8L1.4 729.4L0.6 697.0L0.2 652.2L0.0 512.0L0.2 371.8L0.6 327.0L1.4 294.6L2.5 268.2L4.0 245.7L5.7 225.9L7.8 208.1L10.2 191.9L12.9 177.1L16.0 163.3L19.4 150.6L23.1 138.7L27.2 127.5L31.6 117.1L36.4 107.3L41.6 98.0L47.2 89.4L53.1 81.2L59.5 73.5L66.3 66.3L73.5 59.5L81.2 53.1L89.4 47.2L98.0 41.6L107.3 36.4L117.1 31.6L127.5 27.2L138.7 23.1L150.6 19.4L163.3 16.0L177.1 12.9L191.9 10.2L208.1 7.8L225.9 5.7L245.7 4.0L268.2 2.5L294.6 1.4L327.0 0.6L371.8 0.2L512.0 0.0L652.2 0.2L697.0 0.6L729.4 1.4L755.8 2.5L778.3 4.0L798.1 5.7L815.9 7.8L832.1 10.2L846.9 12.9L860.7 16.0L873.4 19.4L885.3 23.1L896.5 27.2L906.9 31.6L916.7 36.4L926.0 41.6L934.6 47.2L942.8 53.1L950.5 59.5L957.7 66.3L964.5 73.5L970.9 81.2L976.8 89.4L982.4 98.0L987.6 107.3L992.4 117.1L996.8 127.5L1000.9 138.7L1004.6 150.6L1008.0 163.3L1011.1 177.1L1013.8 191.9L1016.2 208.1L1018.3 225.9L1020.0 245.7L1021.5 268.2L1022.6 294.6L1023.4 327.0L1023.8 371.8Z" fill="#000000"/></g>
<path d="M1024.0 512.0L1023.8 652.2L1023.4 697.0L1022.6 729.4L1021.5 755.8L1020.0 778.3L1018.3 798.1L1016.2 815.9L1013.8 832.1L1011.1 846.9L1008.0 860.7L1004.6 873.4L1000.9 885.3L996.8 896.5L992.4 906.9L987.6 916.7L982.4 926.0L976.8 934.6L970.9 942.8L964.5 950.5L957.7 957.7L950.5 964.5L942.8 970.9L934.6 976.8L926.0 982.4L916.7 987.6L906.9 992.4L896.5 996.8L885.3 1000.9L873.4 1004.6L860.7 1008.0L846.9 1011.1L832.1 1013.8L815.9 1016.2L798.1 1018.3L778.3 1020.0L755.8 1021.5L729.4 1022.6L697.0 1023.4L652.2 1023.8L512.0 1024.0L371.8 1023.8L327.0 1023.4L294.6 1022.6L268.2 1021.5L245.7 1020.0L225.9 1018.3L208.1 1016.2L191.9 1013.8L177.1 1011.1L163.3 1008.0L150.6 1004.6L138.7 1000.9L127.5 996.8L117.1 992.4L107.3 987.6L98.0 982.4L89.4 976.8L81.2 970.9L73.5 964.5L66.3 957.7L59.5 950.5L53.1 942.8L47.2 934.6L41.6 926.0L36.4 916.7L31.6 906.9L27.2 896.5L23.1 885.3L19.4 873.4L16.0 860.7L12.9 846.9L10.2 832.1L7.8 815.9L5.7 798.1L4.0 778.3L2.5 755.8L1.4 729.4L0.6 697.0L0.2 652.2L0.0 512.0L0.2 371.8L0.6 327.0L1.4 294.6L2.5 268.2L4.0 245.7L5.7 225.9L7.8 208.1L10.2 191.9L12.9 177.1L16.0 163.3L19.4 150.6L23.1 138.7L27.2 127.5L31.6 117.1L36.4 107.3L41.6 98.0L47.2 89.4L53.1 81.2L59.5 73.5L66.3 66.3L73.5 59.5L81.2 53.1L89.4 47.2L98.0 41.6L107.3 36.4L117.1 31.6L127.5 27.2L138.7 23.1L150.6 19.4L163.3 16.0L177.1 12.9L191.9 10.2L208.1 7.8L225.9 5.7L245.7 4.0L268.2 2.5L294.6 1.4L327.0 0.6L371.8 0.2L512.0 0.0L652.2 0.2L697.0 0.6L729.4 1.4L755.8 2.5L778.3 4.0L798.1 5.7L815.9 7.8L832.1 10.2L846.9 12.9L860.7 16.0L873.4 19.4L885.3 23.1L896.5 27.2L906.9 31.6L916.7 36.4L926.0 41.6L934.6 47.2L942.8 53.1L950.5 59.5L957.7 66.3L964.5 73.5L970.9 81.2L976.8 89.4L982.4 98.0L987.6 107.3L992.4 117.1L996.8 127.5L1000.9 138.7L1004.6 150.6L1008.0 163.3L1011.1 177.1L1013.8 191.9L1016.2 208.1L1018.3 225.9L1020.0 245.7L1021.5 268.2L1022.6 294.6L1023.4 327.0L1023.8 371.8Z" fill="#000000" stroke="#262626" stroke-width="24"/>
<g transform="translate(196.25 137.175) scale(28.35)" fill="#ffffff">
    <path d="M 14.5 7.3500001 L 14.5 7.3500001 C 14.5 7.4280002 14.5 7.7010002 14.353923 8.0685869 C 14.170333 8.5729933 13.772993 8.9703332 13.268587 9.153923 C 12.806606 9.3000002 12.377444 9.3000002 11.519103 9.3000002 L 4.9808967 9.3000002 C 4.1225556 9.3000002 3.6933937 9.3000002 3.2314133 9.153923 C 2.7270068 8.9703332 2.329667 8.5729933 2.1460772 8.0685869 C 2 7.7010002 2 7.4280002 2 7.3500001 L 2 7.3500001 C 2 7.2720001 2 6.9990001 2.1460772 6.6314134 C 2.329667 6.1270069 2.7270068 5.7296671 3.2314133 5.5460773 C 3.6933937 5.4000001 4.1225556 5.4000001 4.9808967 5.4000001 L 11.519103 5.4000001 C 12.377444 5.4000001 12.806606 5.4000001 13.268587 5.5460773 C 13.772993 5.7296671 14.170333 6.1270069 14.353923 6.6314134 C 14.5 6.9990001 14.5 7.2720001 14.5 7.3500001 Z" stroke="#668bf7" stroke-width="1.45" stroke-linejoin="round" fill="#668bf7" />
    <path d="M 10.75 13.65 L 10.75 13.65 C 10.75 13.728 10.75 14.001 10.603923 14.368587 C 10.420333 14.872993 10.022993 15.270333 9.5185867 15.453923 C 9.0566063 15.6 8.6274444 15.6 7.7691033 15.6 L 4.9808967 15.6 C 4.1225556 15.6 3.6933937 15.6 3.2314133 15.453923 C 2.7270068 15.270333 2.329667 14.872993 2.1460772 14.368587 C 2 14.001 2 13.728 2 13.65 L 2 13.65 C 2 13.572 2 13.299 2.1460772 12.931413 C 2.329667 12.427007 2.7270068 12.029667 3.2314133 11.846077 C 3.6933937 11.7 4.1225556 11.7 4.9808967 11.7 L 7.7691033 11.7 C 8.6274444 11.7 9.0566063 11.7 9.5185867 11.846077 C 10.022993 12.029667 10.420333 12.427007 10.603923 12.931413 C 10.75 13.299 10.75 13.572 10.75 13.65 Z" stroke="#ec5d99" stroke-width="1.45" stroke-linejoin="round" fill="#ec5d99" />
    <path d="M 14.5 19.95 L 14.5 19.95 C 14.5 20.028 14.5 20.301 14.353923 20.668587 C 14.170333 21.172993 13.772993 21.570333 13.268587 21.753923 C 12.806606 21.9 12.377444 21.9 11.519103 21.9 L 4.9808967 21.9 C 4.1225556 21.9 3.6933937 21.9 3.2314133 21.753923 C 2.7270068 21.570333 2.329667 21.172993 2.1460772 20.668587 C 2 20.301 2 20.028 2 19.95 L 2 19.95 C 2 19.872 2 19.599 2.1460772 19.231413 C 2.329667 18.727007 2.7270068 18.329667 3.2314133 18.146077 C 3.6933937 18 4.1225556 18 4.9808967 18 L 11.519103 18 C 12.377444 18 12.806606 18 13.268587 18.146077 C 13.772993 18.329667 14.170333 18.727007 14.353923 19.231413 C 14.5 19.599 14.5 19.872 14.5 19.95 Z" stroke="#f6c458" stroke-width="1.45" stroke-linejoin="round" fill="#f6c458" />
  </g>
<g transform="translate(196.25 137.175) scale(28.35)" fill="#ffffff">
    <path d="M 16.5 1.9 L 20.200001 1.9 Q 21 1.9 21 2.7 L 21 4.6999998 L 19.549999 6.8000002 L 19.549999 21.799999 Q 18.35 23.9 17.15 21.799999 L 17.15 6.8000002 L 15.7 4.6999998 L 15.7 2.7 Q 15.7 1.9 16.5 1.9 Z" />
  </g>
</g>
</svg>
`;

export const CAPABILITIES = {
  subtitles: "video.subtitles",
  bodycam: "edit.bodycam",
  interrogation: "edit.interrogation",
  courtroom: "edit.courtroom",
  commentary: "edit.commentary",
  horror: "edit.horror",
  shorts: "edit.shorts",
} as const;

/** Script mode's kinds of work (Writer's capabilities, merged into Edit on Oct 29 2026: the ids stay Writer's, so grants keep their meaning). */
export const SCRIPT_CAPABILITIES = [
  { id: "scripts.interrogation", label: "Interrogation", description: "One case's footage (YouTube, Google Drive or this Mac) into an interrogation script.", group: "Scripts from footage" },
  { id: "scripts.interrogation-compilation", label: "Interrogation compilations", description: "2 to 20 cases in one interrogation script, standard (\"When…\") or hidden.", group: "Scripts from footage" },
  { id: "scripts.foia", label: "FOIA", description: "One case's FOIA footage (bodycam and records) into a FOIA script.", group: "Scripts from footage" },
  { id: "scripts.foia-compilation", label: "Bodycam compilations", description: "2 to 20 bodycam (FOIA) cases in one compilation script, standard (\"When…\") or hidden.", group: "Scripts from footage" },
  { id: "scripts.courtroom", label: "Courtroom", description: "One case's hearing into a courtroom script, including one hearing split across several videos.", group: "Scripts from footage" },
  { id: "scripts.courtroom-compilation", label: "Courtroom compilations", description: "Several cases' hearings in one courtroom script.", group: "Scripts from footage" },
  { id: "scripts.commentary", label: "Commentary", description: "A voiceover essay from articles, videos and Docs, with clips found and placed.", group: "Other scripts" },
  { id: "review.lessons", label: "Teach the scripts from feedback", description: "Turn reviewers' feedback into lessons and keep them. Lessons are shared by every Mac and change everyone's builds.", group: "Teaching" },
];

/** Ideas (Oct 31 2026): a case repackaged into titles and a thumbnail guide, sent to the board. Interrogation, and bodycam (Nov 1). */
export const IDEA_CAPABILITIES = [
  { id: "ideas.interrogation", label: "Interrogation ideas", description: "Repackage cases (YouTube videos, articles) into titles and a thumbnail guide, send them to the Interrogation board's repackaging lanes, and make the changes reviewers ask for there.", group: "Ideas" },
  { id: "ideas.bodycam", label: "Bodycam ideas", description: "Repackage bodycam cases (YouTube videos, articles) into titles and a thumbnail guide, send them to the Raw Channels board's Ideas - Sphe list, and make the changes reviewers ask for there.", group: "Ideas" },
];

/** Edit V2 (Nov 11, Sphe: a "teacher" permission, admins have it by default): who teaches the agent, by changing its skills and the shared templates in V2's cloud. */
export const TEACH_CAPABILITIES = [
  { id: "agent.teach", label: "Teach the agent", description: "Change the in-app agent's skills and the shared effect templates in Edit V2's cloud. What a teacher saves is what every Mac's agent reads next.", group: "Teaching" },
];

/** Whether a capability id is one of the edit styles (voice-overs come with any of them). */
export function isEditing(id: string): boolean {
  return id.startsWith("edit.");
}

export function manifest() {
  return {
    app: "edit",
    version: 1,
    name: "Edit",
    icon: `data:image/svg+xml;base64,${btoa(ICON_SVG)}`,
    capabilities: [
      { id: CAPABILITIES.subtitles, label: "Subtitled videos", description: "Make subtitled videos from Drive footage: subtitles, speakers, mutes, export and the Drive upload.", group: "Kinds of video" },
      { id: CAPABILITIES.bodycam, label: "Bodycam edits", description: "Full edits in the bodycam style: script import, cutting, voice-overs, the agent, research, maps, music, export and review.", group: "Kinds of video" },
      { id: CAPABILITIES.interrogation, label: "Interrogation edits", description: "Full edits in the interrogation style, voice-overs included.", group: "Kinds of video" },
      { id: CAPABILITIES.courtroom, label: "Courtroom edits", description: "Full edits in the courtroom style, voice-overs included.", group: "Kinds of video" },
      { id: CAPABILITIES.commentary, label: "Commentary edits", description: "Narrated video essays, source clips, researched B-roll and motion graphics, voice-overs included.", group: "Kinds of video" },
      { id: CAPABILITIES.horror, label: "Horror edits", description: "Narrated internet-mystery and disturbing-internet documentaries in the analog horror look, voice-overs included.", group: "Kinds of video" },
      { id: CAPABILITIES.shorts, label: "Shorts", description: "9:16 YouTube Shorts: a video's highlights cut to 45–60 seconds, reframed, subtitled and scored.", group: "Kinds of video" },
      ...SCRIPT_CAPABILITIES,
      ...IDEA_CAPABILITIES,
      ...TEACH_CAPABILITIES,
    ],
    presets: [
      { id: "subtitles", label: "Subtitles only", capabilities: [CAPABILITIES.subtitles] },
      { id: "editor", label: "Editor", capabilities: [CAPABILITIES.bodycam, CAPABILITIES.interrogation, CAPABILITIES.courtroom, CAPABILITIES.commentary, CAPABILITIES.horror, CAPABILITIES.shorts, CAPABILITIES.subtitles] },
      { id: "writer", label: "Script writer", capabilities: ["scripts.interrogation", "scripts.interrogation-compilation"] },
      { id: "ideas", label: "Repackager", capabilities: IDEA_CAPABILITIES.map((one) => one.id) },
      { id: "full", label: "Everything", capabilities: [...Object.values(CAPABILITIES), ...SCRIPT_CAPABILITIES.map((one) => one.id), ...IDEA_CAPABILITIES.map((one) => one.id), ...TEACH_CAPABILITIES.map((one) => one.id)] },
    ],
  };
}
