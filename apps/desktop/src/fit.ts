// The call bar's row is a fixed 440 points. Its buttons keep their size and the line's text is
// what gives way, but a first name must stay readable. The faces go as soon as the name would
// be cut at all (they only repeat who is in the call). The keycaps, which show how to take
// control back, go only when the name would be cut below about six characters. Pure, so the
// order is tested; CallBar measures and applies it.

/** About six characters of a name at 13 px, weight 500. */
export const MIN_NAME_PX = 48;

/** 0: everything; 1: no faces; 2: no faces and no keycaps. */
export type Compaction = 0 | 1 | 2;

/**
 * The next step for a row whose name is `shown` points wide out of the `full` it needs, given
 * whether the row has faces and keycaps to give up.
 */
export function compact(level: Compaction, shown: number, full: number, has: { faces: boolean; keys: boolean }): Compaction {
  if (shown >= full) {
    return level;
  }
  if (level === 0 && has.faces) {
    return 1;
  }
  if (shown >= Math.min(full, MIN_NAME_PX)) {
    return level;
  }
  if (level < 2 && has.keys) {
    return 2;
  }
  return level;
}
