import { useDeleteAccount } from '../api/deletion.ts';
import { forgetBrowser } from '../startup.ts';
import { Button, ErrorText } from './ui.tsx';
import { Dialog, DialogFooter } from './modal.tsx';

/** Confirms deleting something for good. */
export function ConfirmDelete(props: { title: string; description: string; action: string; pending: boolean; error: unknown; onConfirm: () => void; onClose: () => void }) {
  return (
    <Dialog open onOpenChange={(open) => !open && props.onClose()} title={props.title} description={props.description}>
      <ErrorText error={props.error} />
      <DialogFooter>
        <Button onClick={props.onClose}>Cancel</Button>
        <Button variant="danger-solid" disabled={props.pending} onClick={props.onConfirm}>
          {props.action}
        </Button>
      </DialogFooter>
    </Dialog>
  );
}

/** Confirms deleting the signed-in person's account. */
export function ConfirmDeleteAccount({ description, onClose }: { description: string; onClose: () => void }) {
  const remove = useDeleteAccount();
  const done = {
    onSuccess: () => {
      forgetBrowser();
      location.assign('/');
    },
  };
  return (
    <ConfirmDelete
      title="Delete your account?"
      description={description}
      action="Delete account"
      pending={remove.isPending}
      error={remove.error}
      onConfirm={() =>
        remove.mutate(undefined, {
          ...done,
        })
      }
      onClose={onClose}
    />
  );
}

