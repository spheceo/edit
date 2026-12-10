// The smallest budget an agent turn may be given (#145): below this the first
// model calls and the edit's context spend nearly all of it, so Claude Code
// stops before any work lands. Five dollars is conservative by design — the
// observed one- and three-dollar turns ended in seconds with nothing applied;
// a turn that is given less money than it needs to start is refused before it
// spends it.
export const MIN_TURN_BUDGET_USD = 5;

export function budgetProblem(budget: number): string | null {
  if (!Number.isFinite(budget) || budget <= 0) return "US dollars (5, 12.50)";
  if (budget < MIN_TURN_BUDGET_USD) return `at least $${MIN_TURN_BUDGET_USD}: less pays for the turn's start and stops before work lands`;
  return null;
}
