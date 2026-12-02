// For Glama's check (start.sh): passes MCP messages from stdin, one JSON-RPC message per line, to a Prattle server
// over Streamable HTTP as the agent whose token is in PRATTLE_TOKEN, and writes each answer to stdout as a line.
//
//   PRATTLE_TOKEN=prattle_... node bridge.ts http://127.0.0.1:7340/
import { createInterface } from 'node:readline';

const url = process.argv[2];
const token = process.env.PRATTLE_TOKEN;
if (!url || !token) {
  console.error('Usage: PRATTLE_TOKEN=<agent token> node bridge.ts <server address>');
  process.exit(2);
}
const headers: Record<string, string> = { 'content-type': 'application/json', accept: 'application/json, text/event-stream', authorization: `Bearer ${token}` };

const send = (message: unknown) => process.stdout.write(`${JSON.stringify(message)}\n`);

for await (const line of createInterface({ input: process.stdin, crlfDelay: Infinity })) {
  if (!line.trim()) continue;
  let message: { id?: unknown; method?: string };
  try {
    message = JSON.parse(line);
  } catch {
    send({ jsonrpc: '2.0', id: null, error: { code: -32700, message: 'Parse error' } });
    continue;
  }
  let answers: { id?: unknown; result?: { protocolVersion?: string } }[] = [];
  let failed = '';
  try {
    const res = await fetch(url, { method: 'POST', headers, body: line });
    const session = res.headers.get('mcp-session-id');
    if (session) headers['mcp-session-id'] = session;
    const body = await res.text();
    const events = res.headers.get('content-type')?.includes('text/event-stream');
    const texts = events ? body.split('\n').filter((l) => l.startsWith('data:')).map((l) => l.slice(5)) : [body];
    answers = texts.filter((t) => t.trim()).map((t) => JSON.parse(t));
    if (!answers.length && !res.ok) failed = `HTTP ${res.status}`;
  } catch (e) {
    failed = String(e);
  }
  // A notification gets no answer.
  if (message.id === undefined) continue;
  for (const answer of answers) {
    // A refused request (401) answers with id null; the answer to a POST is that request's.
    if (answer.id === null) answer.id = message.id;
    if (message.method === 'initialize' && answer.result?.protocolVersion) headers['mcp-protocol-version'] = answer.result.protocolVersion;
    send(answer);
  }
  if (failed) send({ jsonrpc: '2.0', id: message.id, error: { code: -32603, message: failed } });
}
