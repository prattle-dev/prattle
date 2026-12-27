import { useEffect, useState } from 'react';

/**
 * Whether the person has used this window since it last gained focus: moved the pointer over it or pressed a
 * key. Until then a page keeps its one-click action (Connect, Join) off, so a click meant for a window that
 * closed under the pointer (a double-click trick) can't press it. On a touch screen, where nothing hovers,
 * it's on from the start.
 */
export function useArmed(): boolean {
  const touch = matchMedia('(hover: none)').matches;
  const [armed, setArmed] = useState(touch);
  useEffect(() => {
    if (touch) return;
    const arm = (e: Event) => {
      if (e instanceof PointerEvent && !e.movementX && !e.movementY) return;
      if (document.hasFocus()) setArmed(true);
    };
    const disarm = () => setArmed(false);
    window.addEventListener('pointermove', arm);
    window.addEventListener('keydown', arm);
    window.addEventListener('blur', disarm);
    return () => {
      window.removeEventListener('pointermove', arm);
      window.removeEventListener('keydown', arm);
      window.removeEventListener('blur', disarm);
    };
  }, [touch]);
  return armed;
}
