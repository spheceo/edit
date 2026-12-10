import { afterAll, beforeAll, expect, test } from "bun:test";

import * as fs from "node:fs";

import { Effect } from "effect";

import { runtime } from "../src/effect/runtime.ts";
import { kindOf } from "../src/effect/service.ts";
import * as tools from "../src/tools.ts";
import {
  aligned,
  AllowanceUsedUp,
  GatewayDown,
  join,
  joinEvents,
  Jobs,
  Longest,
  MODEL,
  parseScribe,
  plan,
  RELAY_MAX_BYTES,
  RelayBusy,
  RelayMaxBytes,
  RelayTimedOut,
  RequestTimeoutMs,
  RelayUnreachable,
  Retries,
  retryable,
  run,
  serialize,
  timing,
  TooLongForOneRequest,
  transcribeFile,
  TranscriptionRefused,
  wholeBitrate,
  type Word,
} from "../src/transcribe.ts";
import { scratch } from "./helpers/home.ts";
import { MockServer, scribeAnswer } from "./mocks/server.ts";

test("keeps_spoken_words_and_sound_events", () => {
  const transcript = parseScribe({
    language_code: "eng",
    words: [
      { text: "Hello", start: 0.1, end: 0.4, type: "word", speaker_id: "speaker_0", confidence: 0.42 },
      { text: " ", start: 0.4, end: 0.5, type: "spacing" },
      { text: "(laughs)", start: 0.5, end: 0.9, type: "audio_event" },
      { text: "there", start: 0.9, end: 1.2, type: "word", speaker_id: "speaker_0" },
    ],
  });
  expect(transcript.words.length).toBe(2);
  expect(transcript.words[1]!.text).toBe("there");
  expect(transcript.words[0]!.confidence).toBe(0.42);
  expect(transcript.events).toEqual([{ start: 0.5, end: 0.9, label: "laughs" }]);
  expect(transcript.language).toBe("eng");
  expect(transcript.model).toBe("scribe_v3");
});

test("sound events and confidence round-trip in a written transcript", () => {
  const transcript = {
    model: MODEL,
    language: "eng",
    words: [{ text: "Hi", start: 0.5, end: 0.75, confidence: 0.37 }],
    events: [{ start: 0.1, end: 0.45, label: "music" }],
  };
  expect(JSON.parse(serialize(transcript))).toEqual({ ...transcript, events: transcript.events, words: transcript.words });
});

test("no words is an error, and odd times are made sane", () => {
  expect(() => parseScribe({ language_code: "eng" })).toThrow("the transcription service returned no words");
  const transcript = parseScribe({ words: [{ text: " hi ", start: -1, end: -2, type: "word" }] });
  expect(transcript.words).toEqual([{ text: "hi", start: 0, end: -1 }]);
  expect(transcript.language).toBeNull();
});

test("a transcript is written with its fields in order", () => {
  expect(
    serialize({
      model: MODEL,
      language: "eng",
      words: [{ text: "Hi", start: 0.5, end: 0.75, speaker: "speaker_1" }, { text: "you", start: 1, end: 1.5 }],
      speakers: { speaker_1: "Officer", speaker_0: "Jane" },
    }),
  ).toBe(
    '{"model":"scribe_v3","language":"eng","words":[{"text":"Hi","start":0.5,"end":0.75,"speaker":"speaker_1"},{"text":"you","start":1,"end":1.5}],"speakers":{"speaker_0":"Jane","speaker_1":"Officer"}}',
  );
});

const ffmpeg = Bun.which("ffmpeg");

let mock: MockServer;
let restore: () => void;

beforeAll(() => {
  mock = MockServer.start();
  restore = mock.useEnv({ EDIT_RELAY_TOKEN: "relay-token" });
  timing.instant = true;
  tools.forget();
});

afterAll(() => {
  restore();
  mock.stop();
});

test.skipIf(ffmpeg === null)("transcribes through the relay, asking again while it's busy", async () => {
  const { dir, cleanup } = scratch("transcribe");
  try {
    const source = `${dir}/tone.wav`;
    const made = Bun.spawnSync([ffmpeg!, "-v", "error", "-f", "lavfi", "-i", "sine=frequency=440:duration=1", source]);
    expect(made.exitCode).toBe(0);
    mock.on("POST", "/v1/transcribe", () => Response.json({ error: "busy" }, { status: 429 }), 2);
    const target = `${dir}/cache/transcript.json`;
    fs.mkdirSync(`${dir}/cache`);
    await run(source, target);
    const sent = mock.calls("/v1/transcribe", "POST");
    expect(sent.length).toBe(3);
    expect(sent[0]!.headers.get("authorization")).toBe("Bearer relay-token");
    expect(sent[0]!.headers.get("content-type")).toBe("audio/ogg");
    expect(sent[0]!.body.length).toBeGreaterThan(100);
    expect(JSON.parse(fs.readFileSync(target, "utf8"))).toEqual(parseScribe(scribeAnswer()));
    // The audio sent is never left behind.
    expect(fs.existsSync(`${dir}/cache/transcript.ogg`)).toBe(false);

    mock.on("POST", "/v1/transcribe", () => Response.json({ detail: { message: "quota exceeded" } }, { status: 402 }), 1);
    await expect(run(source, `${dir}/cache/again.json`)).rejects.toThrow("transcription failed (402): quota exceeded");
    // The day's allowance used up: told at once, not after minutes of asking again.
    const asked = mock.calls("/v1/transcribe", "POST").length;
    mock.on("POST", "/v1/transcribe", () => Response.json({ error: "Today's transcription allowance for this connection is used up" }, { status: 429 }), 1);
    await expect(run(source, `${dir}/cache/allowance.json`)).rejects.toThrow("allowance");
    expect(mock.calls("/v1/transcribe", "POST").length).toBe(asked + 1);
    // The relay's other daily refusals (its shared budget, the share for hearing again) are told at once too,
    // as the day's allowance (they wait for the reset), never asked again ~7 times over 5 minutes as "busy".
    for (const refusal of ["Edit's shared transcription budget for today is used up; it resets at midnight UTC.", "Today's share for hearing footage again with the case's names is used up; new footage is still heard. It resets at midnight UTC."]) {
      const before = mock.calls("/v1/transcribe", "POST").length;
      mock.on("POST", "/v1/transcribe", () => Response.json({ error: refusal }, { status: 429 }), 1);
      const failed = await run(source, `${dir}/cache/budget-${before}.json`).catch((error: unknown) => error);
      expect((failed as { _tag?: string })._tag ?? (failed as Error).message).toMatch(/AllowanceUsedUp|used up/);
      expect(mock.calls("/v1/transcribe", "POST").length).toBe(before + 1);
    }
    await expect(run(`${dir}/missing.wav`, `${dir}/cache/none.json`)).rejects.toThrow(/^could not extract audio: /);
  } finally {
    cleanup();
  }
});

test.skipIf(ffmpeg === null)("a long file is heard once, whole, for its words and voices; what was heard is kept until the transcript is written", async () => {
  const { dir, cleanup } = scratch("transcribe-kept");
  try {
    const source = `${dir}/tone.wav`;
    expect(Bun.spawnSync([ffmpeg!, "-v", "error", "-f", "lavfi", "-i", "sine=frequency=440:duration=100", source]).exitCode).toBe(0);
    fs.mkdirSync(`${dir}/cache`);
    const target = `${dir}/cache/transcript.json`;
    // 100 s: one request, not pieces and a whole hearing; the first one fails and the second pays only once more.
    const before = mock.calls("/v1/transcribe", "POST").length;
    mock.on("POST", "/v1/transcribe", () => Response.json({ detail: { message: "quota exceeded" } }, { status: 402 }), 1);
    await expect(run(source, target)).rejects.toThrow("quota exceeded");
    mock.on("POST", "/v1/transcribe", () => Response.json(scribeAnswer(["Hello", "there."], "speaker_2")), 1);
    await run(source, target);
    expect(mock.calls("/v1/transcribe", "POST").length - before).toBe(2);
    const written = JSON.parse(fs.readFileSync(target, "utf8")) as { model: string; words: Word[] };
    expect(written.model).toBe("scribe_v3");
    expect(written.words.map((word) => [word.text, word.speaker])).toEqual([["Hello", "speaker_2"], ["there.", "speaker_2"]]);
    // Nothing left beside the transcript: no pieces, no whole hearing, no audio.
    expect(fs.readdirSync(`${dir}/cache`)).toEqual(["transcript.json"]);
    // With the case's names: heard once more, with them.
    const from = mock.calls("/v1/transcribe", "POST").length;
    await run(source, target, ["John Ruetten"], true);
    expect(mock.calls("/v1/transcribe", "POST").slice(from).map((call) => call.query.getAll("keyterm"))).toEqual([["John Ruetten"]]);
  } finally {
    cleanup();
  }
}, 30_000);

test.skipIf(ffmpeg === null)("heard as gibberish with the case's names, it's heard again without them and the clearer stands", async () => {
  const { dir, cleanup } = scratch("transcribe-garbled");
  try {
    const source = `${dir}/tone.wav`;
    expect(Bun.spawnSync([ffmpeg!, "-v", "error", "-f", "lavfi", "-i", "sine=frequency=440:duration=2", source]).exitCode).toBe(0);
    fs.mkdirSync(`${dir}/cache`);
    const garbled = Array.from({ length: 12 }, () => "Привет");
    mock.on("POST", "/v1/transcribe", (request) => Response.json(request.query.getAll("keyterm").length > 0 ? scribeAnswer(garbled) : scribeAnswer(["Hello", "there,", "Detective", "Ruetten."])));
    const before = mock.calls("/v1/transcribe", "POST").length;
    await run(source, `${dir}/cache/transcript.json`, ["John Ruetten"]);
    expect(mock.calls("/v1/transcribe", "POST").slice(before).map((call) => call.query.getAll("keyterm"))).toEqual([["John Ruetten"], []]);
    expect((JSON.parse(fs.readFileSync(`${dir}/cache/transcript.json`, "utf8")) as { words: Word[] }).words.map((word) => word.text)).toEqual(["Hello", "there,", "Detective", "Ruetten."]);
  } finally {
    mock.on("POST", "/v1/transcribe", () => Response.json(scribeAnswer()));
    cleanup();
  }
});

test.skipIf(ffmpeg === null)("listens for the case's names, and asks once without them when Scribe refuses them", async () => {
  const { dir, cleanup } = scratch("transcribe-names");
  try {
    const source = `${dir}/tone.wav`;
    expect(Bun.spawnSync([ffmpeg!, "-v", "error", "-f", "lavfi", "-i", "sine=frequency=440:duration=1", source]).exitCode).toBe(0);
    fs.mkdirSync(`${dir}/cache`);
    const before = mock.calls("/v1/transcribe", "POST").length;
    await run(source, `${dir}/cache/named.json`, ["John Ruetten", "Van Nuys"]);
    const asked = mock.calls("/v1/transcribe", "POST").slice(before);
    expect(asked.map((call) => call.query.getAll("keyterm"))).toEqual([["John Ruetten", "Van Nuys"]]);
    expect(JSON.parse(fs.readFileSync(`${dir}/cache/named.json`, "utf8")).keyterms).toEqual(["John Ruetten", "Van Nuys"]);

    mock.on("POST", "/v1/transcribe", () => Response.json({ detail: { message: "invalid keyterms" } }, { status: 422 }), 1);
    const from = mock.calls("/v1/transcribe", "POST").length;
    await run(source, `${dir}/cache/refused.json`, ["John Ruetten"]);
    expect(mock.calls("/v1/transcribe", "POST").slice(from).map((call) => call.query.getAll("keyterm"))).toEqual([["John Ruetten"], []]);
    // Kept as asked, so they aren't asked (and refused) again.
    expect(JSON.parse(fs.readFileSync(`${dir}/cache/refused.json`, "utf8")).keyterms).toEqual(["John Ruetten"]);
  } finally {
    cleanup();
  }
});

test("a file longer than Scribe hears at once is planned as even parts, each heard with 4 s either side", () => {
  const pieces = plan(100, 40);
  expect(pieces.length).toBe(3);
  expect(pieces[0]).toEqual({ coreFrom: 0, coreTo: 100 / 3, from: 0, to: 100 / 3 + 4 });
  expect(pieces[2]!.to).toBe(100);
  expect(pieces[1]!.from).toBeCloseTo(100 / 3 - 4);
});

const w = (text: string, start: number, speaker?: string): Word => ({ text, start, end: start + 0.3, ...(speaker ? { speaker } : {}) });

test("parts are joined at a word both heard at the same moment, nothing lost or heard twice", () => {
  const pieces = [
    { coreFrom: 0, coreTo: 10, from: 0, to: 14 },
    { coreFrom: 10, coreTo: 20, from: 6, to: 20 },
  ];
  const left = [w("we", 8), w("were", 8.5), w("going", 9.6), w("to", 10.2), w("the", 10.6), w("car", 11)];
  const right = [w("we're", 8.1), w("going", 9.65), w("to", 10.25), w("the", 10.6), w("car", 11.05), w("now", 12)];
  expect(join(pieces, [left, right]).map((word) => word.text)).toEqual(["we", "were", "going", "to", "the", "car", "now"]);
  // Nothing in common: handed over at the seam.
  const quiet = join(pieces, [[w("hello", 9), w("there", 10.5)], [w("hey", 9.2), w("you", 10.6), w("again", 13)]]);
  expect(quiet.map((word) => word.text)).toEqual(["hello", "you", "again"]);
  // Sound events belong to the part whose core their middle is in, so overlapping context never repeats one.
  expect(
    joinEvents(pieces, [
      [
        { start: 8.8, end: 9.8, label: "music" },
        { start: 9.9, end: 10.3, label: "laughter" },
      ],
      [
        { start: 9.9, end: 10.3, label: "laughter" },
        { start: 12.0, end: 12.8, label: "footsteps" },
      ],
    ]),
  ).toEqual([
    { start: 8.8, end: 9.8, label: "music" },
    { start: 9.9, end: 10.3, label: "laughter" },
    { start: 12.0, end: 12.8, label: "footsteps" },
  ]);
});

test("two word lists are lined up by what they say", () => {
  expect(aligned(["a", "b", "c"], ["x", "a", "c"])).toEqual([[0, 1], [2, 2]]);
});

test.skipIf(ffmpeg === null)("a file longer than Scribe hears at once is heard in parts, joined, each part's voices its own", async () => {
  const { dir, cleanup } = scratch("transcribe-parts");
  try {
    const source = `${dir}/long.wav`;
    expect(Bun.spawnSync([ffmpeg!, "-v", "error", "-f", "lavfi", "-i", "sine=frequency=440:duration=100", source]).exitCode).toBe(0);
    fs.mkdirSync(`${dir}/cache`);
    mock.on("POST", "/v1/transcribe", () => Response.json(scribeAnswer(["Hello", "there."], "speaker_0")));
    const before = mock.calls("/v1/transcribe", "POST").length;
    const target = `${dir}/cache/long.json`;
    await runtime.runPromise(transcribeFile(source, target, ["McCall"]).pipe(Effect.provideService(Longest, 40), Effect.provideService(Retries, Retries.instant)));
    const asked = mock.calls("/v1/transcribe", "POST").slice(before);
    // Three parts of at most 40 s, each with the names.
    expect(asked.map((call) => call.query.getAll("keyterm").join())).toEqual(["McCall", "McCall", "McCall"]);
    const written = JSON.parse(fs.readFileSync(target, "utf8"));
    // Each part "heard" Hello there. in its first second: the second and third parts' fall in the
    // context before their seam, which is the part before's, so only the first part's are kept.
    expect(written.words.map((word: Word) => word.text)).toEqual(["Hello", "there."]);
    expect(written.words.map((word: Word) => word.speaker)).toEqual(["1:speaker_0", "1:speaker_0"]);
    expect(written.keyterms).toEqual(["McCall"]);
    expect(fs.readdirSync(`${dir}/cache`)).toEqual(["long.json"]);
  } finally {
    cleanup();
  }
}, 30_000);

test.skipIf(ffmpeg === null)("a gateway timeout (524) is asked again twice, then said", async () => {
  const { dir, cleanup } = scratch("transcribe-gateway");
  try {
    const source = `${dir}/tone.wav`;
    expect(Bun.spawnSync([ffmpeg!, "-v", "error", "-f", "lavfi", "-i", "sine=frequency=440:duration=1", source]).exitCode).toBe(0);
    fs.mkdirSync(`${dir}/cache`);
    const before = mock.calls("/v1/transcribe", "POST").length;
    mock.on("POST", "/v1/transcribe", () => new Response("error code: 524", { status: 524 }), 1);
    await run(source, `${dir}/cache/transcript.json`);
    expect(mock.calls("/v1/transcribe", "POST").length - before).toBe(2);
    expect(JSON.parse(fs.readFileSync(`${dir}/cache/transcript.json`, "utf8"))).toEqual(parseScribe(scribeAnswer()));
    const again = mock.calls("/v1/transcribe", "POST").length;
    mock.on("POST", "/v1/transcribe", () => new Response("error code: 524", { status: 524 }), 3);
    await expect(run(source, `${dir}/cache/later.json`)).rejects.toThrow("transcription failed (524)");
    expect(mock.calls("/v1/transcribe", "POST").length - again).toBe(3);
  } finally {
    cleanup();
  }
});

test("the whole hearing's limit is the relay's, in every environment", () => {
  const toml = fs.readFileSync(`${import.meta.dir}/../../relay/wrangler.toml`, "utf8");
  const limits = [...toml.matchAll(/^MAX_UPLOAD_BYTES = "(\d+)"/gm)].map((found) => Number(found[1]));
  expect(limits.length).toBeGreaterThan(0);
  for (const limit of limits) expect(limit).toBe(RELAY_MAX_BYTES);
});

test("a whole hearing is sent at a rate that fits one request, and none fits past ~10 hours", () => {
  // Nov 1: Mathias's interviews, 4 h 39 min and 5 h 1 min, sent at 32 kbps, were 413 every time.
  for (const seconds of [60, 2 * 3600, 3 * 3600, 4 * 3600 + 39 * 60, 5 * 3600 + 60, 7 * 3600 + 43 * 60, 10 * 3600]) {
    const kbps = wholeBitrate(seconds);
    expect(kbps).not.toBeNull();
    expect(kbps!).toBeLessThanOrEqual(32);
    expect(kbps!).toBeGreaterThanOrEqual(8);
    // What Opus at that rate makes, with room to spare.
    expect((seconds * kbps! * 1000) / 8).toBeLessThan(RELAY_MAX_BYTES * 0.9);
  }
  expect(wholeBitrate(3600)).toBe(32);
  expect(wholeBitrate(11 * 3600)).toBeNull();
});

test("only a busy relay, the gateway and a dropped connection are worth asking again", () => {
  expect(retryable(new RelayBusy({ message: "" }))).toBe(true);
  expect(retryable(new GatewayDown({ status: 524, message: "" }))).toBe(true);
  expect(retryable(new RelayUnreachable({ message: "" }))).toBe(true);
  expect(retryable(new TooLongForOneRequest({ bytes: 1, message: "" }))).toBe(false);
  expect(retryable(new AllowanceUsedUp({ message: "" }))).toBe(false);
  expect(retryable(new TranscriptionRefused({ status: 402, message: "" }))).toBe(false);
});

test.skipIf(ffmpeg === null)("a recording too big for one request is said at once, never asked again", async () => {
  const { dir, cleanup } = scratch("transcribe-413");
  try {
    const source = `${dir}/tone.wav`;
    expect(Bun.spawnSync([ffmpeg!, "-v", "error", "-f", "lavfi", "-i", "sine=frequency=440:duration=1", source]).exitCode).toBe(0);
    fs.mkdirSync(`${dir}/cache`);
    const before = mock.calls("/v1/transcribe", "POST").length;
    mock.on("POST", "/v1/transcribe", () => Response.json({ error: "That recording is too long for one request." }, { status: 413 }), 1);
    await expect(run(source, `${dir}/cache/transcript.json`)).rejects.toThrow("transcription failed (413): That recording is too long for one request.");
    expect(mock.calls("/v1/transcribe", "POST").length - before).toBe(1);
  } finally {
    cleanup();
  }
});

test.skipIf(ffmpeg === null)("a file over the relay's limit at 32 kbps is sent at a rate that fits, and keeps its voices; one too long even for that is said", async () => {
  const { dir, cleanup } = scratch("transcribe-whole-smaller");
  const limit = 300_000;
  try {
    const source = `${dir}/tone.wav`;
    expect(Bun.spawnSync([ffmpeg!, "-v", "error", "-f", "lavfi", "-i", "sine=frequency=440:duration=100", source]).exitCode).toBe(0);
    fs.mkdirSync(`${dir}/cache`);
    // As the relay does: a request over its limit is a 413. A 100 s tone at "32k" is ~550 kB.
    mock.on("POST", "/v1/transcribe", (request) =>
      request.body.length > limit ? Response.json({ error: "That recording is too long for one request." }, { status: 413 }) : Response.json(scribeAnswer(["Hello", "there."], "speaker_3")),
    );
    const before = mock.calls("/v1/transcribe", "POST").length;
    const target = `${dir}/cache/transcript.json`;
    await runtime.runPromise(transcribeFile(source, target).pipe(Effect.provideService(RelayMaxBytes, limit), Effect.provideService(Retries, Retries.instant)));
    const sent = mock.calls("/v1/transcribe", "POST").slice(before);
    expect(sent.length).toBe(1);
    expect(sent[0]!.body.length).toBeLessThanOrEqual(limit);
    const written = JSON.parse(fs.readFileSync(target, "utf8")) as { words: Word[] };
    expect(written.words.some((word) => word.speaker === "speaker_3")).toBe(true);
    expect(fs.readdirSync(`${dir}/cache`)).toEqual(["transcript.json"]);
    // Too long even at the least rate: said at once, nothing sent.
    const from = mock.calls("/v1/transcribe", "POST").length;
    const failed = await runtime.runPromise(transcribeFile(source, `${dir}/cache/tiny.json`).pipe(Effect.provideService(RelayMaxBytes, 20_000), Effect.provideService(Retries, Retries.instant), Effect.flip));
    expect((failed as { _tag: string })._tag).toBe("TooLongForOneRequest");
    expect(mock.calls("/v1/transcribe", "POST").length).toBe(from);
  } finally {
    mock.on("POST", "/v1/transcribe", () => Response.json(scribeAnswer()));
    cleanup();
  }
}, 30_000);

/** A 100 s tone, its cache folder and what a job-hearing run needs: the uploads seen, a quick poll. */
function jobRun(dir: string) {
  const source = `${dir}/tone.wav`;
  expect(Bun.spawnSync([ffmpeg!, "-v", "error", "-f", "lavfi", "-i", "sine=frequency=440:duration=100", source]).exitCode).toBe(0);
  fs.mkdirSync(`${dir}/cache`, { recursive: true });
  const uploads: string[] = [];
  const target = `${dir}/cache/transcript.json`;
  const hear = () =>
    runtime.runPromise(
      transcribeFile(source, target).pipe(
        Effect.provideService(Retries, Retries.instant),
        Effect.provideService(Jobs, { upload: (_path, key) => Effect.sync(() => void uploads.push(key)), longerThan: 60, pollEvery: 5, deadline: "10 seconds" }),
      ),
    );
  const sentWhole = (before: number) => mock.calls("/v1/transcribe", "POST").length - before;
  return { source, target, uploads, hear, sentWhole };
}

test.skipIf(ffmpeg === null)("a long file goes by link: uploaded, started, asked for until Scribe has it, its words and voices kept (Nov 1)", async () => {
  const { dir, cleanup } = scratch("transcribe-job");
  try {
    const run1 = jobRun(dir);
    mock.on("GET", "/health", () => Response.json({ ok: true, jobs: true }), 1);
    mock.on("POST", "/v1/transcribe", () => Response.json(scribeAnswer(["Hello", "there."], "speaker_0")));
    mock.on("POST", "/v1/transcribe/jobs", () => Response.json({ id: "tx1", request: "rq1" }, { status: 202 }), 1);
    let looks = 0;
    mock.on("GET", /^\/v1\/transcribe\/jobs\/tx1$/, () => (++looks < 3 ? Response.json({ pending: true }, { status: 202 }) : Response.json(scribeAnswer(["Hello", "there."], "speaker_3"))));
    const before = mock.calls("/v1/transcribe", "POST").length;
    await run1.hear();
    expect(run1.uploads).toHaveLength(1);
    expect(run1.uploads[0]).toMatch(/^edit\/transcribe\/[0-9a-f-]+\.ogg$/);
    const started = mock.calls("/v1/transcribe/jobs", "POST").at(-1)!;
    expect(started.json<{ key: string }>().key).toBe(run1.uploads[0]!);
    // Asked for until it came, with its request id and audio key for the relay.
    expect(looks).toBe(3);
    const asked = mock.calls("/v1/transcribe/jobs/tx1", "GET").at(-1)!;
    expect(asked.query.get("request")).toBe("rq1");
    expect(asked.query.get("key")).toBe(run1.uploads[0]!);
    // Nothing went through an open connection.
    expect(run1.sentWhole(before)).toBe(0);
    const written = JSON.parse(fs.readFileSync(run1.target, "utf8")) as { words: Word[] };
    expect(written.words.some((word) => word.speaker === "speaker_3")).toBe(true);
    expect(fs.existsSync(`${dir}/cache/transcript.job.json`)).toBe(false);
  } finally {
    cleanup();
  }
}, 30_000);

test.skipIf(ffmpeg === null)("a job a restart cut off is asked for again, never paid for twice; one Scribe failed is said, and forgotten", async () => {
  const { dir, cleanup } = scratch("transcribe-job-again");
  try {
    const run1 = jobRun(dir);
    mock.on("POST", "/v1/transcribe", () => Response.json(scribeAnswer(["Hello", "there."], "speaker_0")));
    // Kept by the run a restart cut off: the same length, an hour old.
    fs.writeFileSync(`${dir}/cache/transcript.job.json`, JSON.stringify({ id: "tx2", request: "rq2", key: "edit/transcribe/kept-1234.ogg", tag: "100", at: Date.now() - 3600_000 }));
    const startsBefore = mock.calls("/v1/transcribe/jobs", "POST").length;
    mock.on("GET", /^\/v1\/transcribe\/jobs\/tx2$/, () => Response.json(scribeAnswer(["Hello", "there."], "speaker_5")), 1);
    await run1.hear();
    expect(run1.uploads).toHaveLength(0);
    expect(mock.calls("/v1/transcribe/jobs", "POST").length).toBe(startsBefore);
    expect((JSON.parse(fs.readFileSync(run1.target, "utf8")) as { words: Word[] }).words.some((word) => word.speaker === "speaker_5")).toBe(true);

    // Scribe failing it: said (Try again may hear it), and the job forgotten so the next run starts afresh.
    fs.rmSync(run1.target, { force: true });
    mock.on("GET", "/health", () => Response.json({ ok: true, jobs: true }), 1);
    mock.on("POST", "/v1/transcribe/jobs", () => Response.json({ id: "tx3", request: "rq3" }, { status: 202 }), 1);
    mock.on("GET", /^\/v1\/transcribe\/jobs\/tx3$/, () => Response.json({ error: "Scribe couldn't hear it: audio too quiet" }, { status: 502 }), 1);
    await expect(run1.hear()).rejects.toThrow("audio too quiet");
    expect(fs.existsSync(run1.target)).toBe(false);
    expect(fs.existsSync(`${dir}/cache/transcript.job.json`)).toBe(false);
  } finally {
    cleanup();
  }
}, 30_000);

test.skipIf(ffmpeg === null)("a job the relay refuses for itself is sent in one request, never stopping the import (the first live test, Nov 1)", async () => {
  const { dir, cleanup } = scratch("transcribe-job-refused");
  try {
    const run1 = jobRun(dir);
    mock.on("GET", "/health", () => Response.json({ ok: true, jobs: true }), 1);
    mock.on("POST", "/v1/transcribe/jobs", () => Response.json({ detail: { message: "The webhook ID 'x' is not configured for speech-to-text in this workspace." } }, { status: 400 }), 1);
    mock.on("POST", "/v1/transcribe", () => Response.json(scribeAnswer(["Hello", "there."], "speaker_3")));
    const before = mock.calls("/v1/transcribe", "POST").length;
    await run1.hear();
    expect(run1.sentWhole(before)).toBe(1);
    expect((JSON.parse(fs.readFileSync(run1.target, "utf8")) as { words: Word[] }).words.some((word) => word.speaker === "speaker_3")).toBe(true);
  } finally {
    cleanup();
  }
}, 30_000);

test.skipIf(ffmpeg === null)("a relay without jobs hears it in one request, nothing uploaded", async () => {
  const { dir, cleanup } = scratch("transcribe-no-jobs");
  try {
    const run1 = jobRun(dir);
    mock.on("GET", "/health", () => Response.json({ ok: true, transcription: true }), 1);
    mock.on("POST", "/v1/transcribe", () => Response.json(scribeAnswer(["Hello", "there."], "speaker_3")));
    const before = mock.calls("/v1/transcribe", "POST").length;
    await run1.hear();
    expect(run1.uploads).toHaveLength(0);
    expect(run1.sentWhole(before)).toBe(1);
  } finally {
    cleanup();
  }
}, 30_000);

test.skipIf(ffmpeg === null)("a relay that doesn't answer in time is abandoned and asked again; an answer that isn't Scribe's is said at once", async () => {
  const { dir, cleanup } = scratch("transcribe-slow");
  try {
    const source = `${dir}/tone.wav`;
    expect(Bun.spawnSync([ffmpeg!, "-v", "error", "-f", "lavfi", "-i", "sine=frequency=440:duration=1", source]).exitCode).toBe(0);
    fs.mkdirSync(`${dir}/cache`);
    const before = mock.calls("/v1/transcribe", "POST").length;
    // The first answer comes after the time allowed: abandoned, then asked again.
    mock.on("POST", "/v1/transcribe", async () => (await Bun.sleep(1500), Response.json(scribeAnswer())), 1);
    const quick = <E, R>(work: Effect.Effect<void, E, R>) => work.pipe(Effect.provideService(RequestTimeoutMs, 300), Effect.provideService(Retries, Retries.instant));
    await runtime.runPromise(quick(transcribeFile(source, `${dir}/cache/slow.json`)));
    expect(mock.calls("/v1/transcribe", "POST").length - before).toBe(2);
    expect(JSON.parse(fs.readFileSync(`${dir}/cache/slow.json`, "utf8")).words.length).toBeGreaterThan(0);

    // A 200 that isn't Scribe's words: not a transcript of nothing, and not asked again.
    const from = mock.calls("/v1/transcribe", "POST").length;
    mock.on("POST", "/v1/transcribe", () => Response.json({ words: "not a list" }), 1);
    const failed = await runtime.runPromise(quick(transcribeFile(source, `${dir}/cache/odd.json`)).pipe(Effect.flip));
    expect((failed as { _tag: string })._tag).toBe("AnswerUnreadable");
    expect(kindOf(failed)).toBe("permanent");
    expect(mock.calls("/v1/transcribe", "POST").length - from).toBe(1);
  } finally {
    cleanup();
  }
}, 30_000);

test("each transcription failure has a kind: what Edit asks again, what Try again is offered for", () => {
  expect(kindOf(new RelayBusy({ message: "" }))).toBe("temporary");
  expect(kindOf(new RelayTimedOut({ message: "" }))).toBe("temporary");
  expect(kindOf(new AllowanceUsedUp({ message: "" }))).toBe("later");
  expect(kindOf(new TooLongForOneRequest({ bytes: 1, message: "" }))).toBe("permanent");
  expect(kindOf(new TranscriptionRefused({ status: 402, message: "" }))).toBe("later");
  expect(kindOf(new TranscriptionRefused({ status: 400, message: "" }))).toBe("permanent");
});

// Killer Pastor in dev (Nov 8): heard again through a proxy that played only its first 3 minutes, a 1 h 52 min
// recording's transcript became 323 words. Heard again, a much shorter transcript never replaces the one it had.
test.skipIf(ffmpeg === null)("heard again, a transcript far shorter than the one it had is refused and the old one stands", async () => {
  const { dir, cleanup } = scratch("transcribe-shorter");
  try {
    const source = `${dir}/tone.wav`;
    expect(Bun.spawnSync([ffmpeg!, "-v", "error", "-f", "lavfi", "-i", "sine=frequency=440:duration=1", source]).exitCode).toBe(0);
    const target = `${dir}/cache/transcript.json`;
    fs.mkdirSync(`${dir}/cache`);
    const old = { model: MODEL, language: "eng", words: [{ text: "long", start: 0, end: 1 }, { text: "ago", start: 600, end: 601 }] };
    fs.writeFileSync(target, JSON.stringify(old));
    mock.on("POST", "/v1/transcribe", () => Response.json(scribeAnswer()), 1);
    await expect(run(source, target, [], true)).rejects.toThrow("heard again it reached only");
    expect(JSON.parse(fs.readFileSync(target, "utf8"))).toEqual(old);
  } finally {
    cleanup();
  }
});
