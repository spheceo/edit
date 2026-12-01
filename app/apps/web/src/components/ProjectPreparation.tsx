import { useEffect, useRef, useState } from "react";

import { request } from "../lib/api";
import { loadChannels, useChannels } from "../lib/channels";
import { navigate } from "../lib/route";
import { ChannelPicker } from "./Channels";
import { Loader } from "./Logo";
import { Button } from "./ui";

type Result = { state: "ready"; moved?: true } | { state: "choose-channel" };

/** Keeps the editor out of view until the project is ready, or a channel is picked. */
export function ProjectPreparation({ id, lane, onReady }: {
  id: string;
  lane: "edit" | "script";
  onReady: () => void | Promise<void>;
}) {
  const { channels, failed } = useChannels();
  const [picked, setPicked] = useState<string | null>(null);
  const [choosing, setChoosing] = useState(false);
  const [working, setWorking] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const ready = useRef(onReady);
  ready.current = onReady;
  const attempt = useRef<(channel?: string) => Promise<void>>(async () => {});

  useEffect(() => {
    let alive = true;
    const root = lane === "edit" ? "/api/projects" : "/api/writer/scripts";
    const prepare = async (channel?: string) => {
      setWorking(true);
      setError(null);
      try {
        const answer = await request<Result>("POST", `${root}/${encodeURIComponent(id)}/prepare`, channel === undefined ? {} : { channel });
        if (!alive) return;
        if (answer.state === "choose-channel") {
          setChoosing(true);
          void loadChannels();
        } else {
          await ready.current();
        }
      } catch (cause) {
        if (alive) setError(cause instanceof Error ? cause.message : String(cause));
      } finally {
        if (alive) setWorking(false);
      }
    };
    attempt.current = prepare;
    void prepare();
    return () => { alive = false; };
  }, [id, lane]);

  if (working) return (
    <div className="flex h-full flex-1 items-center justify-center">
      <Loader label="Preparing your project…" />
    </div>
  );

  return (
    <div className="flex h-full flex-1 items-center justify-center p-8">
      <form className="flex w-full max-w-[480px] flex-col gap-4" onSubmit={(event) => {
        event.preventDefault();
        if (!choosing || picked !== null) void attempt.current(picked ?? undefined);
      }}>
        {choosing && <>
          <h2 className="text-[16px] font-semibold text-fg">Choose a channel for this {lane}</h2>
          {channels === null ? (
            failed === null ? <Loader size={28} label="Loading channels…" /> : (
              <Button type="button" variant="subtle" onClick={() => void loadChannels()}>Try loading channels again</Button>
            )
          ) : channels.length === 0 ? (
            <p className="text-[13px] text-muted">Ask an admin to give you access to a channel.</p>
          ) : <ChannelPicker lane={lane} channels={channels} value={picked} onChange={setPicked} />}
        </>}
        {error !== null && <p role="alert" className="text-[13px] text-danger">{error}</p>}
        <div className="flex justify-end gap-2">
          <Button type="button" variant="subtle" onClick={() => navigate("/")}>All projects</Button>
          <Button type="submit" variant="primary" disabled={choosing && picked === null}>
            {error !== null ? "Try again" : "Continue"}
          </Button>
        </div>
      </form>
    </div>
  );
}
