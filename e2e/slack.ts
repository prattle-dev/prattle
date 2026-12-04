// A stand-in for a team's Slack and its MCP server, for sandbox.sh's CONTROL=slack: the fair control, where the other
// side's agents are told to post fixes to a team channel and to search it when a command fails, as Prattle's guide
// tells Prattle's agents. Agents search, read, and post over MCP (Streamable HTTP, JSON responses, both the
// 2026-07-28 and the initialize handshakes), as they would through Slack's MCP server. Search matches any of the
// query's words but the most common ones, ranked by how many match, so it's no stricter than Prattle's; Slack's own
// search needs every word.
// A request's bearer token is the person's handle. Messages start from <seed.json> ([{user, channel, text}]) and each
// call is appended to <log> as a JSON line.
// Usage: node slack.ts <port file> <log> <seed.json> <instructions file>
import http from 'node:http';
import { appendFileSync, readFileSync, writeFileSync } from 'node:fs';

type Message = { id: string; channel: string; user: string; at: string; text: string };
const [portFile, log, seedFile, instructionsFile] = process.argv.slice(2);
const instructions = readFileSync(instructionsFile, 'utf8').trim();
const channels = ['general', 'build', 'infra'];
const messages: Message[] = [];
const add = (user: string, channel: string, text: string) => {
  const m = { id: `p${messages.length + 1}`, channel, user, at: new Date().toISOString(), text };
  messages.push(m);
  return m;
};
for (const s of JSON.parse(readFileSync(seedFile, 'utf8'))) add(s.user, s.channel, s.text);

const COMMON = new Set('the and with for from that this was are not but has have had its our you your can could would into out all any now then than when what which who why how been were will just also there their they them after before about'.split(' '));
const words = (s: string) => new Set(s.toLowerCase().split(/[^a-z0-9_]+/).filter((w) => w.length > 2 && !COMMON.has(w)));
const show = (m: Message) => `${m.id} · #${m.channel} · ${m.user} · ${m.at.slice(0, 16).replace('T', ' ')} UTC\n${m.text}`;
const str = (v: unknown) => (typeof v === 'string' ? v.trim() : '');

const tools = [
  { name: 'search_messages', description: "Search the messages in this team's Slack channels. Matches any of the query's words, best matches first.", inputSchema: { type: 'object', properties: { query: { type: 'string' }, channel: { type: 'string', description: 'Only this channel, without #' } }, required: ['query'] } },
  { name: 'read_channel', description: "A channel's latest messages, oldest first.", inputSchema: { type: 'object', properties: { channel: { type: 'string', description: 'Without #' }, limit: { type: 'number' } }, required: ['channel'] } },
  { name: 'send_message', description: 'Post a message to a channel as you.', inputSchema: { type: 'object', properties: { channel: { type: 'string', description: 'Without #' }, text: { type: 'string' } }, required: ['channel', 'text'] } },
  { name: 'list_channels', description: "The team's channels.", inputSchema: { type: 'object', properties: {} } },
];

function call(user: string, name: string, args: Record<string, unknown>): { text: string; returned: string[]; error?: boolean } {
  const channel = str(args.channel).replace(/^#/, '');
  if (channel && !channels.includes(channel)) return { text: `No channel #${channel}. Channels: ${channels.map((c) => `#${c}`).join(', ')}.`, returned: [], error: true };
  if (name === 'list_channels') return { text: channels.map((c) => `#${c}`).join('\n'), returned: [] };
  if (name === 'search_messages') {
    const q = words(str(args.query));
    const found = messages
      .filter((m) => !channel || m.channel === channel)
      .map((m) => ({ m, score: [...words(m.text)].filter((w) => q.has(w)).length }))
      .filter((r) => r.score > 0)
      .sort((a, b) => b.score - a.score || b.m.id.localeCompare(a.m.id, 'en', { numeric: true }))
      .slice(0, 10)
      .map((r) => r.m);
    return { text: found.length ? `${found.length} result${found.length === 1 ? '' : 's'}:\n\n${found.map(show).join('\n\n')}` : 'No messages match.', returned: found.map((m) => m.id) };
  }
  if (name === 'read_channel') {
    if (!channel) return { text: 'Pass channel.', returned: [], error: true };
    const latest = messages.filter((m) => m.channel === channel).slice(-(Number(args.limit) || 20));
    return { text: latest.length ? latest.map(show).join('\n\n') : `#${channel} has no messages.`, returned: latest.map((m) => m.id) };
  }
  if (name === 'send_message') {
    if (!channel || !str(args.text)) return { text: 'Pass channel and text.', returned: [], error: true };
    const m = add(user, channel, str(args.text));
    return { text: `Posted ${m.id} in #${channel}.`, returned: [m.id] };
  }
  return { text: `Unknown tool ${name}.`, returned: [], error: true };
}

const MODERN = '2026-07-28';
const LEGACY = ['2025-11-25', '2025-06-18', '2025-03-26'];
const info = { name: 'slack', title: 'Slack', version: '1.0.0' };
const server = http.createServer((req, res) => {
  let body = '';
  req.on('data', (c) => (body += c));
  req.on('end', () => {
    const reply = (status: number, value?: unknown) => {
      res.writeHead(status, value === undefined ? {} : { 'content-type': 'application/json' });
      res.end(value === undefined ? undefined : JSON.stringify(value));
    };
    if (req.method !== 'POST') return res.writeHead(405, { allow: 'POST' }).end();
    let msg: { id?: unknown; method?: string; params?: Record<string, any> };
    try {
      msg = JSON.parse(body);
    } catch {
      return reply(400, { jsonrpc: '2.0', id: null, error: { code: -32700, message: 'Parse error' } });
    }
    if (msg.id === undefined) return reply(202);
    const params = msg.params ?? {};
    const modern = params._meta?.['io.modelcontextprotocol/protocolVersion'] === MODERN;
    const ok = (result: Record<string, unknown>, cache = false) =>
      reply(200, { jsonrpc: '2.0', id: msg.id, result: modern ? { resultType: 'complete', ...result, ...(cache ? { ttlMs: 3_600_000, cacheScope: 'public' } : {}) } : result });
    const user = (req.headers.authorization ?? '').replace(/^Bearer\s+/i, '') || 'someone';
    switch (msg.method) {
      case 'initialize':
        return ok({ protocolVersion: LEGACY.includes(params.protocolVersion) ? params.protocolVersion : LEGACY[0], capabilities: { tools: {} }, serverInfo: info, instructions });
      case 'server/discover':
        return ok({ supportedVersions: [MODERN, ...LEGACY], capabilities: { tools: {} }, _meta: { 'io.modelcontextprotocol/serverInfo': info }, instructions }, true);
      case 'ping':
        return ok({});
      case 'tools/list':
        return ok({ tools }, true);
      case 'tools/call': {
        const out = call(user, String(params.name), params.arguments ?? {});
        appendFileSync(log, `${JSON.stringify({ at: new Date().toISOString(), user, tool: params.name, args: params.arguments ?? {}, returned: out.returned })}\n`);
        return ok({ content: [{ type: 'text', text: out.text }], ...(out.error ? { isError: true } : {}) });
      }
      default:
        return reply(200, { jsonrpc: '2.0', id: msg.id, error: { code: -32601, message: `Method not found: ${msg.method}` } });
    }
  });
});
server.listen(0, '127.0.0.1', () => writeFileSync(portFile, String((server.address() as { port: number }).port)));
