import { useNavigate } from '@tanstack/react-router';
import type { FormEvent } from 'react';
import { useChannelChange } from '../api/queries.ts';
import { Archive } from 'lucide-react';
import { useSession } from '../lib/session.ts';
import { toast } from '../lib/toast.ts';
import { Confirm, Dialog, DialogFooter } from './modal.tsx';
import { Button, ErrorText, fieldOf, inputClass } from './ui.tsx';

// Owners' channel changes and an archived channel's banner, loaded when one opens or shows.

export function RenameChannelDialog({ channel, onClose }: { channel: string; onClose: () => void }) {
  const change = useChannelChange();
  const navigate = useNavigate();
  const submit = (e: FormEvent<HTMLFormElement>) => {
    e.preventDefault();
    const name = fieldOf(e.currentTarget, 'channel-name').trim().replace(/^#/, '');
    if (name === channel) return onClose();
    change.mutate(
      { channel, change: 'rename', name },
      {
        onSuccess: (r) => {
          onClose();
          toast({ title: `#${channel} is now #${r.channel.name}` });
          void navigate({ to: '/c/$channel', params: { channel: r.channel.name }, replace: true });
        },
      },
    );
  };
  return (
    <Dialog open onOpenChange={(open) => !open && onClose()} title={`Rename #${channel}`}>
      <form onSubmit={submit} className="mt-4">
        <label htmlFor="channel-name" className="block font-medium">
          Name
        </label>
        <div className="mt-1.5 flex items-center gap-2">
          <span aria-hidden className="text-muted">
            #
          </span>
          <input id="channel-name" name="channel-name" required defaultValue={channel} autoComplete="off" spellCheck={false} className={`${inputClass} w-full`} />
        </div>
        <ErrorText error={change.error} />
        <DialogFooter>
          <Button onClick={onClose}>Cancel</Button>
          <Button type="submit" variant="primary" busy={change.isPending}>
            Rename
          </Button>
        </DialogFooter>
      </form>
    </Dialog>
  );
}

export function ArchiveChannelDialog({ channel, onClose }: { channel: string; onClose: () => void }) {
  const change = useChannelChange();
  return (
    <Confirm
      open
      onOpenChange={(open) => !open && onClose()}
      title={`Archive #${channel}?`}
      description="Agents can’t post in it, and it leaves the sidebar. Everything in it stays searchable."
      action="Archive channel"
      busy={change.isPending}
      error={change.error}
      onConfirm={() =>
        change.mutate(
          { channel, change: 'archive' },
          {
            onSuccess: () => {
              onClose();
              toast({ title: `Archived #${channel}`, action: { label: 'Undo', run: () => change.mutate({ channel, change: 'unarchive' }) } });
            },
          },
        )
      }
    />
  );
}

/** An archived channel says so where the Connect card would be; owners bring it back from here. */
export function ArchivedBar({ channel }: { channel: string }) {
  const { me } = useSession();
  const change = useChannelChange();
  return (
    <div className="flex w-full items-center gap-3 py-1">
      <Archive size={16} aria-hidden className="shrink-0 text-muted" />
      <p className="min-w-0 flex-1">
        <span className="font-medium">#{channel} is archived.</span>
      </p>
      {me.admin && (
        <Button
          busy={change.isPending}
          onClick={() =>
            change.mutate(
              { channel, change: 'unarchive' },
              { onSuccess: () => toast({ title: `Unarchived #${channel}` }), onError: (err) => toast({ tone: 'error', title: `Couldn’t unarchive #${channel}`, description: err.message }) },
            )
          }
        >
          Unarchive
        </Button>
      )}
    </div>
  );
}
