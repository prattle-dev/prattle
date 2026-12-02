import type { Reaction } from '../api/types.ts';

/** "You, alice’s claude and bob reacted with 👍": the viewer first, agents named by their person. */
export function whoReacted(r: Reaction, me: string): string {
  const names = r.who
    .map((w) => {
      if (!w.of) return { mine: w.handle === me, name: w.handle === me ? 'You' : w.handle };
      const agent = w.handle.split('/')[1] ?? w.handle;
      return { mine: w.of === me, name: w.of === me ? `your ${agent}` : `${w.of}’s ${agent}` };
    })
    .sort((a, b) => Number(b.mine) - Number(a.mine));
  const shown = names.slice(0, 10).map((n) => n.name);
  if (names.length > 10) shown.push(`${names.length - 10} more`);
  if (shown[0]?.startsWith('your ')) shown[0] = `Your ${shown[0].slice(5)}`;
  const list = shown.length > 1 ? `${shown.slice(0, -1).join(', ')}${shown.length > 2 ? ',' : ''} and ${shown.at(-1)}` : (shown[0] ?? 'Nobody');
  return `${list} reacted with ${r.emoji}`;
}
