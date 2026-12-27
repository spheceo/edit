// What a link to a card or a board names, on Trello or on Kanban (kanban.spheceo.com, the team's own front for Trello:
// its boards and cards go by Trello's short ids, so either link is the same card). The pages' and the relay's one rule;
// the server's and the command's are `card_id` (script/trello.rs, edit-cli's card.rs).

/** The card a link opens, or the board when it opens no card. */
export type Place = { card: string } | { board: string };

const ID = "([A-Za-z0-9]{6,32})(?![A-Za-z0-9])";
const TRELLO = new RegExp(String.raw`^(?:https?://)?(?:www\.)?trello\.com/([bc])/${ID}`, "iu");
const KANBAN = new RegExp(String.raw`^(?:https?://)?kanban\.spheceo\.com/b/${ID}`, "iu");
const OPEN_CARD = new RegExp(String.raw`^[^#]*[?&]card=${ID}`, "u");

export function placeOf(link: string): Place | null {
  const given = link.trim();
  const trello = TRELLO.exec(given);
  if (trello !== null) return trello[1].toLowerCase() === "c" ? { card: trello[2] } : { board: trello[2] };
  const kanban = KANBAN.exec(given);
  if (kanban === null) return null;
  const card = OPEN_CARD.exec(given);
  return card === null ? { board: kanban[1] } : { card: card[1] };
}

export function isCard(link: string): boolean {
  const place = placeOf(link);
  return place !== null && "card" in place;
}

/** A card's link as Trello writes it, which every version of Edit reads. */
export const cardLink = (id: string) => `https://trello.com/c/${id}`;
