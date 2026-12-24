// P0.5: N browsers ask questions over /relay/ws (UserDO and QueryDO) while M fake aligners hold
// /relay/aligner (NodeDO) and answer every retrieval with canned chunks, all through the gateway.
//
// Run through load/run.py, which brings the stack up, seeds the workspace and writes the
// fixture this script reads. Environment (all optional but FIXTURE):
//   FIXTURE      path to the fixture JSON (users' tokens, nodes' one-time connect tokens)
//   BASE_WS      ws://127.0.0.1:28787 (the stack's gateway)
//   BROWSERS     concurrent browser sockets (default 20)
//   ALIGNERS     fake aligners, at most the fixture's node count (default: all of them)
//   DURATION_S   how long browsers keep asking (default 120)
//   WARMUP_S     aligners connect this long before browsers start (default 10)
//   THINK_MS     pause between one answer and the next question (default 1000)
//   ALIGNER_MS   simulated search time per retrieval (default 50)
//   CHUNKS       chunks per search answer, capped at the request's top_k (default 5)
//   TIMEOUT_S    an answer that takes longer counts as a timeout (default 60)

import { check } from 'k6';
import exec from 'k6/execution';
import { Counter, Rate, Trend } from 'k6/metrics';
import ws from 'k6/ws';

const fixture = JSON.parse(open(__ENV.FIXTURE));
const BASE_WS = __ENV.BASE_WS || 'ws://127.0.0.1:28787';
const BROWSERS = Number(__ENV.BROWSERS || 20);
const ALIGNERS = Math.min(Number(__ENV.ALIGNERS || fixture.nodes.length), fixture.nodes.length);
const DURATION_S = Number(__ENV.DURATION_S || 120);
const WARMUP_S = Number(__ENV.WARMUP_S || 10);
const THINK_MS = Number(__ENV.THINK_MS || 1000);
const ALIGNER_MS = Number(__ENV.ALIGNER_MS || 50);
const CHUNKS = Number(__ENV.CHUNKS || 5);
const TIMEOUT_MS = Number(__ENV.TIMEOUT_S || 60) * 1000;

const PROMPTS = [
  'What were the quarterly figures in the planning documents?',
  'Summarise what the documents say about the budget.',
  'Which document mentions the supplier contract, and what does it say?',
  'What is the policy on remote work?',
];
// Filler that makes a chunk about the size of a real one (~700 characters).
const FILLER = ' The figures were reviewed by the planning group and recorded for the next cycle.'.repeat(8);

const firstToken = new Trend('answer_first_token', true);
const answerTotal = new Trend('answer_total', true);
const answerOk = new Rate('answer_ok');
const answerFailed = new Counter('answer_failed');
const retrievals = new Counter('aligner_retrievals');
const retrievalTime = new Trend('aligner_retrieval_gap', true);
const alignerDrops = new Counter('aligner_dropped');

export const options = {
  scenarios: {
    aligners: {
      executor: 'per-vu-iterations', exec: 'aligner', vus: ALIGNERS, iterations: 1,
      maxDuration: `${WARMUP_S + DURATION_S + TIMEOUT_MS / 1000 + 30}s`,
    },
    browsers: {
      executor: 'per-vu-iterations', exec: 'browser', vus: BROWSERS, iterations: 1,
      startTime: `${WARMUP_S}s`, maxDuration: `${DURATION_S + TIMEOUT_MS / 1000 + 30}s`,
    },
  },
  summaryTrendStats: ['avg', 'min', 'med', 'p(90)', 'p(95)', 'p(99)', 'max'],
};

function answerRetrieval(node, msg) {
  const p = msg.payload || {};
  const reply = { v: 2, type: 'retrieve_response', request_id: msg.request_id, ok: true };
  if (p.mode === 'sources') {
    reply.source_names = Array.from({ length: CHUNKS }, (_, n) => `doc-${n}.md`);
  } else if (!p.mode || p.mode === 'search') {
    reply.results = Array.from({ length: Math.min(CHUNKS, p.top_k || 5) }, (_, n) => ({
      text: `${node.name} doc-${n}: the quarterly figure is ${(n + 1) * 100}.${FILLER}`,
      score: 0.9 - n * 0.05,
      source: `doc-${n}.md`,
      chunk_id: `${node.name}-${n}`,
      level: 'A',
      vertical: 'text',
      metadata: {},
    }));
  } // schema and sql: an empty, successful answer (the fake node has no tables)
  return JSON.stringify(reply);
}

// One fake node: holds its socket until the browsers are done and answers what it is sent. Its
// connect token is good once: a dropped socket stays dropped (and is counted).
export function aligner() {
  const node = fixture.nodes[exec.scenario.iterationInTest];
  const holdMs = (WARMUP_S + DURATION_S) * 1000 + TIMEOUT_MS + 5000;
  let closedByUs = false;
  const res = ws.connect(`${BASE_WS}/relay/aligner`, { headers: { 'Sec-WebSocket-Protocol': node.token } }, (socket) => {
    socket.on('open', () => socket.setInterval(() => socket.send('{"type":"ping"}'), 30000));
    socket.on('message', (raw) => {
      const msg = JSON.parse(raw);
      if (msg.type === 'ping') {
        socket.send('{"type":"pong"}');
      } else if (msg.type === 'retrieve') {
        retrievals.add(1);
        const received = Date.now();
        const reply = answerRetrieval(node, msg);
        const send = () => { socket.send(reply); retrievalTime.add(Date.now() - received); };
        if (ALIGNER_MS > 0) socket.setTimeout(send, ALIGNER_MS); else send();
      }
    });
    socket.setTimeout(() => { closedByUs = true; socket.close(); }, holdMs);
  });
  check(res, { 'aligner handshake accepted': (r) => r && r.status === 101 });
  if (!closedByUs) alignerDrops.add(1);
}

// One browser tab: one socket, questions back to back (with think time) for DURATION_S.
// An answer past TIMEOUT_S counts as a timeout; the tab still waits for it before asking again,
// as UserDO answers "busy" to a second question on a socket. UserDO's own frames (hello, started)
// are not the answer's and are passed over.
export function browser() {
  const token = fixture.users[exec.vu.idInTest % fixture.users.length];
  const stopAt = Date.now() + DURATION_S * 1000;
  let asked = 0;
  const res = ws.connect(`${BASE_WS}/relay/ws`, { headers: { 'Sec-WebSocket-Protocol': token } }, (socket) => {
    let sent = 0; // when the open question was sent; 0: none open
    let question = 0;
    let gotToken = false;
    let timedOut = false;
    const next = () => {
      sent = 0;
      if (Date.now() >= stopAt) socket.close();
      else socket.setTimeout(ask, THINK_MS);
    };
    const ask = () => {
      const mine = ++question;
      sent = Date.now();
      gotToken = false;
      timedOut = false;
      socket.send(JSON.stringify({ prompt: PROMPTS[(exec.vu.idInTest + asked++) % PROMPTS.length], deep_mode: false }));
      // k6/ws has no clearTimeout: the timer checks it is still the same question.
      socket.setTimeout(() => {
        if (question === mine && sent && !timedOut) { timedOut = true; answerOk.add(false); answerFailed.add(1, { code: 'timeout' }); }
      }, TIMEOUT_MS);
    };
    socket.on('open', ask);
    socket.setTimeout(() => socket.close(), DURATION_S * 1000 + TIMEOUT_MS + 5000); // a server that never answers
    socket.on('message', (raw) => {
      if (!sent) return;
      const frame = JSON.parse(raw);
      if (frame.type === 'token' && !gotToken) {
        gotToken = true;
        if (!timedOut) firstToken.add(Date.now() - sent);
      } else if (frame.type === 'done' || frame.type === 'error') {
        if (!timedOut) {
          answerOk.add(frame.type === 'done');
          if (frame.type === 'done') answerTotal.add(Date.now() - sent);
          else answerFailed.add(1, { code: frame.code || 'error' });
        }
        next();
      }
    });
    socket.on('close', () => { if (sent && !timedOut) { answerOk.add(false); answerFailed.add(1, { code: 'closed' }); } });
  });
  check(res, { 'browser handshake accepted': (r) => r && r.status === 101 });
}
