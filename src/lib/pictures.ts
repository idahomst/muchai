// The list of pictures attached for an edit — `request.ref_images` — as pure
// operations. Picture 1 (index 0) is the base being edited and decides the
// output size; the others supply parts. The engine numbers them in this order,
// so the order is what the user's "Picture 2" refers to.
// No runtime imports: tests/ui/pictures.test.mjs loads this file directly.

/** Each extra picture costs memory and time on every step; Qwen's
 *  multi-picture edit is documented for 1–3 inputs. */
export const MAX_PICTURES = 3;

/** Append `paths` in order, skipping any already attached. `refused` counts the
 *  new paths that did not fit under `max`; `duplicates` those already there. */
export function addPictures(
  list: string[],
  paths: string[],
  max = MAX_PICTURES,
): { list: string[]; refused: number; duplicates: number } {
  const next = [...list];
  let refused = 0;
  let duplicates = 0;
  for (const p of paths) {
    if (next.includes(p)) { duplicates++; continue; }
    if (next.length >= max) refused++;
    else next.push(p);
  }
  return { list: next, refused, duplicates };
}

/** Remove one picture; the ones after it move up (Picture 2 becomes Picture 1). */
export function removePicture(list: string[], index: number): string[] {
  return list.filter((_, i) => i !== index);
}

/** Move one picture a place earlier (-1) or later (1); unchanged at either end. */
export function movePicture(list: string[], index: number, delta: -1 | 1): string[] {
  const to = index + delta;
  if (index < 0 || index >= list.length || to < 0 || to >= list.length) return list;
  const next = [...list];
  [next[index], next[to]] = [next[to], next[index]];
  return next;
}

/** Swap the picture in one slot for another file. A file already attached in a
 *  different slot is refused (the list comes back unchanged). */
export function replacePicture(list: string[], index: number, path: string): string[] {
  const at = list.indexOf(path);
  if (at !== -1 && at !== index) return list;
  return list.map((p, i) => (i === index ? path : p));
}

/** Replace the file `target` wherever it is now. The file dialog does not block
 *  the window, so the list can change while it is open: aim at the file, not
 *  at the slot it was in. Unchanged if `target` is gone. */
export function replaceFile(list: string[], target: string, path: string): string[] {
  const at = list.indexOf(target);
  return at === -1 ? list : replacePicture(list, at, path);
}

/** "Edit this image": it becomes Picture 1, replacing the current one, and the
 *  other pictures stay (minus the image itself if it was among them). */
export function withBase(list: string[], path: string, max = MAX_PICTURES): string[] {
  return [path, ...list.slice(1).filter((p) => p !== path)].slice(0, max);
}

/** Whether Picture 1 is now a different file — the moment the output size must
 *  follow it. An emptied list is not a change of base. */
export function baseChanged(before: string[], after: string[]): boolean {
  return after.length > 0 && after[0] !== before[0];
}

/** A history thumbnail dragged onto the picture slots carries its image path
 *  under this type. A private type, so a drag from anywhere else (text, a
 *  file from the file manager) is never mistaken for one. */
export const HISTORY_DRAG_TYPE = "application/x-muchai-history";

type DragData = { types: readonly string[]; getData(type: string): string } | null;

/** During dragover only the types are readable, not the data. */
export function isHistoryDrag(dt: DragData): boolean {
  return !!dt && dt.types.includes(HISTORY_DRAG_TYPE);
}

/** The dragged image's path on drop, or null for any other drag. */
export function draggedHistoryPath(dt: DragData): string | null {
  if (!isHistoryDrag(dt)) return null;
  return dt!.getData(HISTORY_DRAG_TYPE) || null;
}
