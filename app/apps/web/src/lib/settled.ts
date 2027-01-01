import { useEffect, useState } from "react";

/**
 * Whether `on` has been true for `ms`, and a way to start that wait again. A
 * send button that turns into Stop in the same place caught the second click
 * of a double-click, or a click on a send that seemed slow, and stopped the
 * work just asked for (Oct 30: "Claude stopped: Stopped by you", twice, on
 * builds nobody stopped). Someone still clicking as the wait ran out stopped
 * it all the same (Jan 1, twice), so each click during it starts it again.
 */
export function useSettled(on: boolean, ms = 1500): [boolean, () => void] {
  const [settled, setSettled] = useState(false);
  const [again, setAgain] = useState(0);
  useEffect(() => {
    setSettled(false);
    if (!on) return;
    const timer = window.setTimeout(() => setSettled(true), ms);
    return () => window.clearTimeout(timer);
  }, [on, ms, again]);
  return [on && settled, () => setAgain((count) => count + 1)];
}
