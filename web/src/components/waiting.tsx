// People > Waiting for approval, after GitHub's and Discord's member lists and Figma's
// seat requests: everyone waiting for an owner, newest first, 25 at a time, each with their address and how and when
// they joined, and the count beside the title. Two or more get checkboxes, to approve or deny many at once in a dialog
// that says how many; more than ten get a search and a filter by how they joined, whose counts show a burst from one
// invite link.
import { ChevronDown, Search } from 'lucide-react';
import { useEffect, useRef, useState } from 'react';
import { useDecide, useDecideMany, useInviteLink, useSetInviteLink, useWaiting, waitingHandles } from '../api/queries.ts';
import type { JoinWay, WaitingPerson } from '../api/types.ts';
import { cx } from '../lib/format.ts';
import { toast } from '../lib/toast.ts';
import { Dialog, DialogFooter } from './modal.tsx';
import { Time } from './people.tsx';
import { Panel, Row, Section } from './settings.tsx';
import { Button, ErrorText, Menu, MenuChoices, inputClass } from './ui.tsx';

const WAYS: Record<JoinWay, string> = { invite: 'Invite link', domain: 'Email domain', invitation: 'Invitation', github: 'GitHub' };
const HOW: Record<string, string> = { invite: 'invite link', google: 'email domain', email: 'email domain', domain: 'email domain', github: 'GitHub organization' };
// The most one request decides on (access.rs DECIDE_MAX).
const MOST = 1000;

const how = (p: WaitingPerson) => (p.joined_by === 'invitation' ? (p.invited_by ? `invited by @${p.invited_by}` : 'invitation') : HOW[p.joined_by ?? '']);
const count = (n: number) => n.toLocaleString('en-US');
const people = (n: number) => `${count(n)} ${n === 1 ? 'person' : 'people'}`;

/** `value` once it has stayed the same for `ms`, so a search asks the server once typing pauses. */
function useSettled(value: string, ms: number) {
  const [settled, setSettled] = useState(value);
  useEffect(() => {
    const t = setTimeout(() => setSettled(value), ms);
    return () => clearTimeout(t);
  }, [value, ms]);
  return settled;
}

export function WaitingList() {
  const [by, setBy] = useState<JoinWay | ''>('');
  const [text, setText] = useState('');
  const q = useSettled(text.trim(), 250);
  const waiting = useWaiting(by, q);
  const approve = useDecide(true);
  const deny = useDecide(false);
  const [selected, setSelected] = useState<ReadonlySet<string>>(new Set());
  const [asking, setAsking] = useState<'approve' | 'deny' | null>(null);
  const [selecting, setSelecting] = useState(false);
  const all = useRef<HTMLInputElement>(null);
  // After deciding on a selection its buttons go, so focus moves to Select all, once the dialog has given it back.
  const refocus = useRef(false);
  useEffect(() => {
    if (asking || !refocus.current) return;
    refocus.current = false;
    const t = setTimeout(() => all.current?.focus(), 0);
    return () => clearTimeout(t);
  }, [asking]);
  const first = waiting.data?.pages[0];
  // A new search or filter starts a new selection, and a filter whose last person was decided goes back to everyone.
  useEffect(() => setSelected(new Set()), [by, q]);
  useEffect(() => {
    if (by && first && !first.counts[by]) setBy('');
  }, [by, first]);
  const list = waiting.data?.pages.flatMap((p) => p.people) ?? [];
  const shown = list.map((p) => p.handle);
  const allShown = shown.length > 0 && shown.every((h) => selected.has(h));
  const someShown = !allShown && shown.some((h) => selected.has(h));
  useEffect(() => {
    if (all.current) all.current.indeterminate = someShown;
  });
  if (waiting.isError)
    return (
      <Section title="Waiting for approval">
        <ErrorText error={waiting.error} />
      </Section>
    );
  const everyone = first?.counts.everyone ?? 0;
  if (!first || !everyone) return null;
  const { total, full } = first;
  const ways = (Object.keys(WAYS) as JoinWay[]).filter((w) => first.counts[w]);
  const toggle = (handle: string) =>
    setSelected((s) => {
      const next = new Set(s);
      if (!next.delete(handle)) next.add(handle);
      return next;
    });
  const selectAll = async () => {
    setSelecting(true);
    try {
      setSelected(new Set((await waitingHandles(by, q)).handles));
    } catch (e) {
      toast({ tone: 'error', title: 'Couldn’t select everyone', description: (e as Error).message });
    } finally {
      setSelecting(false);
    }
  };
  const decideOne = (p: WaitingPerson, yes: boolean) =>
    (yes ? approve : deny).mutate({ handle: p.handle }, { onSuccess: () => toast({ title: `@${p.handle} ${yes ? 'approved' : 'denied'}` }) });
  const busy = approve.isPending || deny.isPending;
  return (
    <Section
      id="waiting"
      title={
        <>
          Waiting for approval <span className="ml-1 text-muted tabular-nums">{count(everyone)}</span>
        </>
      }
      description={full}
    >
      {everyone > 10 && (
        <div className="mb-3 flex flex-wrap items-center gap-2">
          <div className="relative min-w-[min(100%,15rem)] flex-1">
            <Search size={14} aria-hidden className="pointer-events-none absolute top-1/2 left-2.5 -translate-y-1/2 text-faint" />
            <input type="search" value={text} onChange={(e) => setText(e.target.value)} aria-label="Search people waiting" placeholder="Search by handle or email" spellCheck={false} autoComplete="off" className={cx(inputClass, 'w-full pl-8')} />
          </div>
          {ways.length > 1 && (
            <Menu
              align="end"
              label="Show"
              trigger={
                <button type="button" className="inline-flex h-8 items-center gap-1.5 rounded-lg bg-btn px-2.5 text-sm font-medium shadow-[inset_0_0_0_1px_var(--btn-ring)] hover:bg-btn-hover data-[state=open]:bg-btn-hover">
                  <span className="text-muted">Show:</span>
                  {by ? WAYS[by] : 'Everyone'}
                  <ChevronDown size={14} aria-hidden className="text-muted" />
                </button>
              }
            >
              <MenuChoices
                value={by}
                options={[['' as const, 'Everyone', everyone] as const, ...ways.map((w) => [w, WAYS[w], first.counts[w] ?? 0] as const)].map(([value, label, n]) => ({
                  value,
                  label: (
                    <span className="flex flex-1 items-center justify-between gap-6">
                      {label}
                      <span className="text-muted tabular-nums">{count(n)}</span>
                    </span>
                  ),
                }))}
                onChange={setBy}
              />
            </Menu>
          )}
        </div>
      )}
      <Panel list>
        {everyone > 1 && (
          <div className="flex min-h-14 flex-wrap items-center gap-x-3 gap-y-2 py-3">
            <label className={cx('flex items-center gap-3 font-medium', !shown.length && 'text-muted')}>
              <input ref={all} type="checkbox" checked={allShown} disabled={!shown.length} onChange={() => setSelected(allShown ? new Set() : new Set([...selected, ...shown]))} className="size-4 shrink-0 accent-accent" />
              <span aria-live="polite">{selected.size ? `${count(selected.size)} selected` : 'Select all'}</span>
            </label>
            {/* One button that selects everyone, then clears, so focus stays on it. */}
            {allShown && total > shown.length && (
              <button
                type="button"
                aria-disabled={selecting || undefined}
                onClick={() => {
                  if (selecting) return;
                  if (selected.size < Math.min(total, MOST)) return void selectAll();
                  setSelected(new Set());
                  all.current?.focus();
                }}
                className="font-medium text-link hover:underline aria-disabled:opacity-60"
              >
                {selected.size >= Math.min(total, MOST) ? 'Clear selection' : total > MOST ? `Select the newest ${count(MOST)}` : `Select all ${count(total)}`}
              </button>
            )}
            {selected.size > 0 && (
              <span className="flex items-center gap-2 max-sm:w-full sm:ml-auto">
                {full ? (
                  <FullApprove />
                ) : (
                  <Button variant="primary" onClick={() => setAsking('approve')}>
                    Approve
                  </Button>
                )}
                <Button onClick={() => setAsking('deny')}>Deny</Button>
              </span>
            )}
          </div>
        )}
        {list.length ? (
          list.map((p) => (
            <Row
              key={p.handle}
              htmlFor={everyone > 1 ? `waiting-${p.handle}` : undefined}
              icon={everyone > 1 && <input id={`waiting-${p.handle}`} type="checkbox" checked={selected.has(p.handle)} onChange={() => toggle(p.handle)} className="size-4 shrink-0 accent-accent" />}
              label={`@${p.handle}`}
              hint={
                <>
                  {[p.email, how(p)].filter(Boolean).join(' · ')} · <Time ts={p.pending_since} className="text-muted" />
                </>
              }
            >
              {full ? (
                <FullApprove />
              ) : (
                <Button variant="primary" disabled={busy} aria-label={`Approve @${p.handle}`} onClick={() => decideOne(p, true)}>
                  Approve
                </Button>
              )}
              <Button disabled={busy} aria-label={`Deny @${p.handle}`} onClick={() => decideOne(p, false)}>
                Deny
              </Button>
            </Row>
          ))
        ) : (
          <Row muted label={q ? `No results for “${q}”` : 'No results'} />
        )}
      </Panel>
      <ErrorText error={approve.error ?? deny.error} />
      {waiting.hasNextPage && (
        <div className="mt-4 ml-4 flex flex-wrap items-center gap-3">
          <Button busy={waiting.isFetchingNextPage} onClick={() => void waiting.fetchNextPage()}>
            Show more
          </Button>
          <span className="text-muted">
            {count(shown.length)} of {count(total)} shown
          </span>
        </div>
      )}
      {asking && (
        <DecideDialog
          approve={asking === 'approve'}
          handles={[...selected]}
          byLink={by === 'invite' || list.some((p) => p.joined_by === 'invite' && selected.has(p.handle))}
          onDone={() => {
            setSelected(new Set());
            refocus.current = true;
          }}
          onClose={() => setAsking(null)}
        />
      )}
    </Section>
  );
}

/** Approve while the workspace has no room for anyone waiting: the service's way to make room, else nothing to press. */
function FullApprove() {
  return (
    <Button variant="primary" disabled>
      Approve
    </Button>
  );
}

/** Approve or deny everyone selected, saying how many. Denying people who joined with the invite link offers to reset it, so it stops working. */
function DecideDialog({ approve, handles, byLink, onDone, onClose }: { approve: boolean; handles: string[]; byLink: boolean; onDone: () => void; onClose: () => void }) {
  const decide = useDecideMany();
  const link = useInviteLink();
  const setLink = useSetInviteLink();
  const offerReset = !approve && byLink && !!link.data?.url;
  let charged = '';
  let linkRejoins = offerReset;
  const [reset, setReset] = useState(true);
  const n = people(handles.length);
  const verb = approve ? 'Approve' : 'Deny';
  // The dialog stays open until both calls finish: a mutation's callbacks don't run once it's gone.
  const go = async () => {
    let decided: string[];
    try {
      decided = (await decide.mutateAsync({ approve, handles })).decided;
    } catch {
      return; // shown under the text
    }
    onDone();
    const skipped = handles.length - decided.length;
    const title = `${people(decided.length)} ${approve ? 'approved' : 'denied'}`;
    const gone = skipped ? `${people(skipped)} ${skipped === 1 ? 'was' : 'were'} no longer waiting.` : undefined;
    if (!(offerReset && reset)) toast({ title, description: gone });
    else {
      try {
        await setLink.mutateAsync(true);
        toast({ title, description: [gone, 'The invite link is reset; share the new one.'].filter(Boolean).join(' ') });
      } catch (e) {
        toast({ tone: 'error', title: `${title}, but the invite link wasn’t reset`, description: `${(e as Error).message} Reset it under Who can join.` });
      }
    }
    onClose();
  };
  return (
    <Dialog
      open
      onOpenChange={(open) => !open && onClose()}
      title={`${verb} ${n}?`}
      description={
        approve
          ? `They get in at once, and can read every channel and connect agents.${charged}`
          : linkRejoins
            ? 'They’re removed. Anyone with the invite link can join with it again until it’s reset.'
            : 'They’re removed, and can’t join again until an owner adds them back.'
      }
    >
      {offerReset && (
        <label className="mt-4 flex items-start gap-2.5 text-sm">
          <input type="checkbox" checked={reset} onChange={(e) => setReset(e.target.checked)} className="mt-[3px] size-4 shrink-0 accent-accent" />
          Reset the invite link too, so it stops working
        </label>
      )}
      <ErrorText error={decide.error} />
      <DialogFooter>
        <Button onClick={onClose}>Cancel</Button>
        <Button variant={approve ? 'primary' : 'danger-solid'} busy={decide.isPending || setLink.isPending} onClick={() => void go()}>
          {verb} {n}
        </Button>
      </DialogFooter>
    </Dialog>
  );
}
