
// Links to copy, as Slack's Copy link makes them: whoever opens one lands on what it names if they can read it.

/** A channel or DM. */
export function channelLink(channel: string) {
  let path = `/c/${encodeURIComponent(channel)}`;
  return location.origin + path;
}

/** A thread, open beside its channel. */
export const threadLink = (channel: string, thread: number) => `${channelLink(channel)}?t=${thread}`;

/** A message, marked where it is: a post in its channel, a reply in its thread. */
export const messageLink = (m: { channel: string; id: number; thread_id: number }) => (m.id === m.thread_id ? `${channelLink(m.channel)}?m=${m.id}` : `${threadLink(m.channel, m.thread_id)}&m=${m.id}`);
