// The shared conversation on a team document. A workspace supplies its pictures,
// model policy and any version context. Delivery, drafts and progress work alike.
import { useRef, type ReactNode } from "react";
import { workKey } from "../lib/account";
import { conversationEntries, type KeptRun, type KeptTurn } from "../lib/agentTurns";
import type { ChatUploads } from "../lib/chatFiles";
import { useEditor } from "../lib/store";
import { working } from "../lib/teamApi";
import { AgentChat, type ChatAdapter } from "./AgentPanel";

type Document<T> = {
  id: string;
  chat: (KeptTurn & { images?: T[] })[];
  createdAt: number;
  run: (KeptRun & { state: string; step?: string; holder: string }) | null;
};

export function TeamChat<T>({ lane, doc, composer, files, api, picture, version, onSending, onAsked, model, placeholder, children }: {
  lane: "idea" | "thumbnail";
  doc: Document<T>;
  composer?: string;
  files: ChatUploads;
  api: { chat: (id: string, text: string, images: T[], version?: string) => Promise<unknown>; stop: (id: string) => Promise<unknown> };
  picture: (image: T) => { name: string; url: string };
  version?: string;
  onSending?: () => void;
  onAsked: () => void;
  model: ChatAdapter["model"];
  placeholder: string;
  children: ReactNode;
}) {
  const { id, run } = doc;
  const key = `${lane}:${id}`;
  const toastError = useEditor((state) => state.toastError);
  const running = working(doc);
  const entries = conversationEntries(doc.chat, doc.createdAt, running ? run : null, (turn) =>
    (turn.images ?? []).map((image) => ({ ...picture(image), kind: "image" as const })),
  );
  const step = run?.step && !/^(Claude is working|Waiting for a turn)$/.test(run.step) ? run.step : undefined;
  const quiet = run && run.trace === undefined && run.tools === undefined && run.said === undefined;
  // An upload can complete after opening a different document.
  const open = useRef(key);
  open.current = key;
  const refresh = () => { if (open.current === key) onAsked(); };
  return (
    <AgentChat adapter={{
      key, composer: composer ?? key,
      source: { entries, running, loaded: true },
      followUps: { lane, id, started: refresh, capture: () => { onSending?.(); return { version }; } },
      deliver: async (message, attached) => {
        onSending?.();
        await api.chat(id, message, attached.map((file) => file.landed as T), version);
        refresh();
      },
      stop: () => void api.stop(id).then(refresh, (error: unknown) => toastError(error, "stop it")),
      times: "inert",
      files, model, placeholder,
      draft: workKey(`${lane}s.chat-draft.${id}`),
      thinking: running ? step ?? (quiet ? `On ${run.holder}` : undefined) : undefined,
      empty: children,
    }} />
  );
}
