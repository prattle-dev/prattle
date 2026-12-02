// Stands in for react-remove-scroll. Radix's dialogs, menus and popovers import it, but render it only
// around Radix's own overlay or a modal menu or popover, and this app uses neither: dialogs draw their own
// backdrop (Radix's overlay injects a <style> element, which the CSP blocks) and menus pass modal={false}.
// styles.css locks page scrolling while a dialog is open instead.
import type { ReactNode } from 'react';

export const RemoveScroll = ({ children }: { children?: ReactNode }) => children;
