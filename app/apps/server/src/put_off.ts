/**
 * Words that say work wasn't got to, not that it can't be done ("Not done:
 * zoom-out freeze not yet fixed", "not reached this turn"). Nov 6, JJ's four
 * reviews on Sphe's Mac: the agents fixed 41 of 110 notes and left the other
 * 69 with feedback_unfixed reasons like these.
 */
export function putOff(reason: string): boolean {
  return /^\W*not (done|changed|checked|fixed|reached|adjusted|built|touched|looked at)\b|this turn|\bnot (yet|reached)\b|wasn['’]?t reached|\bstill (needs?|to (do|be)|open)\b|didn['’]?t get to|ran out of|next turn|for later|\btimed? ?out\b|dropped out|needs? doing|\bweren['’]?t touched\b|\bisn['’]?t built\b/i.test(reason);
}
