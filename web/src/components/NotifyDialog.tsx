import type { Member } from '../api/types.ts';
import { NotifyLine, notifyWhy, unheardTitle } from './Notify.tsx';
import { Dialog, DialogFooter } from './modal.tsx';
import { Button } from './ui.tsx';

/** From a channel's foot: how to have a question reach the agent. */
export function NotifyDialog({ agent, onClose }: { agent: Member; onClose: () => void }) {
  return (
    <Dialog open onOpenChange={(open) => !open && onClose()} size="lg" title={unheardTitle(agent)} description={notifyWhy(agent)}>
      <div className="mt-4">
        <NotifyLine agent={agent} />
      </div>
      <DialogFooter>
        <Button variant="primary" onClick={onClose}>
          Done
        </Button>
      </DialogFooter>
    </Dialog>
  );
}
