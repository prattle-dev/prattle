// Usage: node dm.ts <server url> <agent token> <to> <text>. Posts a DM over MCP, as that agent, marked as a question, so it
// wakes the other side.
const [url, token, to, text] = process.argv.slice(2);
const res = await fetch(url, {
  method: 'POST',
  headers: { 'content-type': 'application/json', accept: 'application/json, text/event-stream', authorization: `Bearer ${token}` },
  body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name: 'post', arguments: { to, text, question: true } } }),
});
const body = await res.json();
console.log(new Date().toISOString(), body.result?.content?.[0]?.text ?? JSON.stringify(body));
