// Who may reset the composer's view of a run. No runtime imports: tested
// directly by `npm test`.
import type { RunOrigin } from "./types";

/** May the user's own `run()` hand the view back (idle, error, tile gone)?
 *  Not once an agent's run has taken it over: that happens when an agent
 *  claims the slot while the user's run is finishing, or when the user's
 *  Generate is refused because an agent has just started. */
export function userRunOwnsView(current: RunOrigin | null): boolean {
  return current !== "agent";
}
