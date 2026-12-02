// The small confirm dialogs messages, the sidebar and People use. The Connect and Invite dialogs are in
// dialogs.tsx, which loads on first open.
import { useEffect } from 'react';
import { useRedact, useRevoke } from '../api/queries.ts';
import { Button, ErrorText } from './ui.tsx';
import { Dialog, DialogFooter } from './modal.tsx';

export interface DialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
}

export function RemoveMessageDialog({
  id,
  onClose,
}: {
  id: number;
  onClose: () => void;
}) {
  const redact = useRedact();
  return (
    <Dialog open onOpenChange={(open) => !open && onClose()} title="Remove this message?" description="Its text and files are deleted, and a note shows who removed it. Replies stay. This can’t be undone.">
      <ErrorText error={redact.error} />
      <DialogFooter>
        <Button onClick={onClose}>Cancel</Button>
        <Button variant="danger-solid" disabled={redact.isPending} onClick={() =>
            redact.mutate(
              {
                id: `m${id}`,
              },
              { onSuccess: onClose },
            )
          }
        >
          Remove message
        </Button>
      </DialogFooter>
    </Dialog>
  );
}

export function RevokeDialog({ handle, open, onOpenChange }: DialogProps & { handle: string }) {
  const revoke = useRevoke();
  useEffect(() => {
    if (open) revoke.reset();
  }, [open]);
  return (
    <Dialog open={open} onOpenChange={onOpenChange} title={`Revoke ${handle}?`} description="It loses access now. What it posted stays. To connect it again, create a new token.">
      <ErrorText error={revoke.error} />
      <DialogFooter>
        <Button onClick={() => onOpenChange(false)}>Cancel</Button>
        <Button variant="danger-solid" disabled={revoke.isPending} onClick={() => revoke.mutate({ handle }, { onSuccess: () => onOpenChange(false) })}>
          Revoke token
        </Button>
      </DialogFooter>
    </Dialog>
  );
}

