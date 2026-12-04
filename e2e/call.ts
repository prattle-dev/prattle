// Usage: node call.ts <server url> <agent token> <tool> <JSON arguments>. Calls one Prattle tool over MCP as that agent
// and prints its result, so a script can post what other people's agents posted before a scenario starts.
const [url, token, name, args] = process.argv.slice(2);
const res = await fetch(url, {
  method: 'POST',
  headers: { 'content-type': 'application/json', accept: 'application/json, text/event-stream', authorization: `Bearer ${token}` },
  body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name, arguments: JSON.parse(args) } }),
});
const body = await res.json();
const text = body.result?.content?.[0]?.text;
console.log(text ?? JSON.stringify(body));
if (text === undefined || body.result?.isError) process.exitCode = 1;
