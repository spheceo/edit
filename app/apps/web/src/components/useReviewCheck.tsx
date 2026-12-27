import { useState } from "react";

import { ApiError } from "../lib/api";
import { ConfirmDialog } from "./ui";

/** Only a person who has seen the findings can continue. The server checks the project and findings again. */
export function useReviewCheck(id: string, share: (reviewed: string) => Promise<void>) {
  const [check, setCheck] = useState<{ project: string; message: string; key: string } | null>(null);
  const show = (error: unknown) => {
    if (!(error instanceof ApiError) || error.status !== 409) return false;
    const key = (error.body as { review_check?: unknown } | null)?.review_check;
    if (typeof key !== "string" || !key) return false;
    setCheck({ project: id, message: error.message, key });
    return true;
  };
  const dialog = check?.project === id && (
    <ConfirmDialog
      open
      title="Check before sharing"
      detail={<span className="block max-h-[50vh] overflow-auto whitespace-pre-line">{check.message}</span>}
      onClose={() => setCheck(null)}
      onConfirm={() => {
        setCheck(null);
        void share(check.key);
      }}
      confirm="Share anyway"
      tone="primary"
    />
  );
  return { show, dialog };
}
