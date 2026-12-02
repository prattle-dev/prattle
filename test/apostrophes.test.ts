// The web app, the server's own pages and its emails use ’, as the website does: a straight
// apostrophe in a word fails. This file checks the web app's text. Text written for agents keeps straight ones.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { webStrings } from './curly.ts';

const ROOT = fileURLToPath(new URL('..', import.meta.url));

test('the web app’s text uses ’', async () => {
  assert.deepEqual(await webStrings(ROOT), []);
});
