// Spec 0001 experiment. Replay uses strings only. Never run a submitted function.
import assert from 'node:assert/strict';

// The host issues this request. A client can only submit text, never review or confirm.
export function request(client, id, target, read) {
  const base = read(); // Host returns the full saved text or undefined on any read failure.
  const record = JSON.parse(base);
  assert.equal(record.target + '@' + record.rev, target);
  let state = 'waiting', text;
  function check() {
    if (['waiting', 'pending', 'reviewed'].includes(state) && read() !== base) state = 'stale';
    return state;
  }
  return {
    check,
    receive(sender, packet) {
      if (sender !== client || packet?.request !== id) return 'wrong request';
      const body = packet.body;
      if (typeof body !== 'string' || !body.isWellFormed() || Buffer.byteLength(body) > 24000) return 'invalid';
      // Check the experiment's envelope, not syntax or the correctness of the rule.
      const lines = body.split(/\r?\n/);
      if (lines[0] !== '// ' + target || !/^\/\/ \S/.test(lines[1]) ||
          lines[2] !== '// 准确率走势与最长达标区间' ||
          lines[3] !== 'function analyze(points, threshold, through) {' || !lines.slice(4, -2).join('').trim() ||
          lines.at(-2) !== '}' || lines.at(-1) !== '// End: ' + id) return 'invalid';
      if (check() !== 'waiting') {
        if (state === 'pending' || state === 'reviewed') return body === text ? 'duplicate' : 'conflict';
        return state;
      }
      text = body;
      state = 'pending';
      return state;
    },
    review() {
      if (['pending', 'reviewed'].includes(check())) { state = 'reviewed'; return text; }
    },
    cancel() {
      if (check() === 'waiting') state = 'cancelled';
    },
    reject() {
      if (check() === 'reviewed') state = 'rejected';
    },
    confirm(reviewed) {
      if (check() !== 'reviewed' || reviewed !== text) return;
      state = 'confirmed';
      return text; // Dry run: return the reviewed string, never interpret it.
    },
  };
}

assert.equal(typeof import.meta.main, 'boolean', 'Use Node.js with import.meta.main (tested on 24.11.0)');
if (import.meta.main) {
  assert.equal(process.argv.length, 2, 'Expected no arguments');
  const record = {target: 'w-demo/t17', rev: 2, through: 5, threshold: 91};
  const target = 'w-demo/t17@2', base = JSON.stringify(record);
  let saved = base;
  const open = id => request('client', id, target, () => saved);
  const packet = (id, to = target) => ({request: id, body: '// ' + to + '\r\n// 规则\r\n// 准确率走势与最长达标区间' +
    '\r\nfunction analyze(points, threshold, through) {' +
    '\r\n\tthrow Error("只传文本 🧪");  \r\n}\r\n// End: ' + id});
  const a = open('a'), b = open('b'), A = packet('a'), B = packet('b');
  const other = JSON.stringify({...record, target: 'w-other/t17'});
  const c = request('client', 'c', 'w-other/t17@2', () => other);
  assert.equal(c.receive('client', packet('c')), 'invalid');
  assert.equal(c.receive('client', packet('c', 'w-other/t17@2')), 'pending');
  assert.equal(a.receive('other client', A), 'wrong request');
  assert.equal(a.receive('client', B), 'wrong request');
  for (const body of [A.body.slice(0, -1), A.body.replace('demo', 'other'), B.body, '', null,
    A.body.replace('// 规则', ''), A.body.replace('准确率', ''), A.body.replace(/\tthrow.*/, ''),
    A.body.replace('🧪', '测'.repeat(8000)), A.body.replace('🧪', '\uD800')]) {
    assert.equal(a.receive('client', {...A, body}), 'invalid');
    assert.equal(a.check(), 'waiting');
  }
  assert.equal(b.receive('client', B), 'pending');
  b.cancel(); // A pending cancellation arrives after the proposal. It is not a rejection.
  assert.equal(b.check(), 'pending');
  b.reject();
  assert.equal(b.check(), 'pending');
  assert.equal(b.confirm(B.body), undefined);
  const review = b.review();
  assert.equal(c.confirm(c.review()), packet('c', 'w-other/t17@2').body);
  assert.equal(b.receive('client', B), 'duplicate');
  assert.equal(b.receive('client', {...B, body: B.body.replace('🧪', '新稿')}), 'conflict');
  assert.equal(a.receive('client', A), 'pending');
  assert.equal(b.confirm(a.review()), undefined);
  a.reject();
  assert.equal(a.receive('client', A), 'rejected');
  assert.equal(a.confirm(A.body), undefined);
  assert.deepEqual(Buffer.from(review), Buffer.from(B.body));
  assert.equal(b.confirm(review.replaceAll('\r\n', '\n')), undefined);
  assert.deepEqual(Buffer.from(b.confirm(review)), Buffer.from(B.body));
  assert.equal(b.confirm(review), undefined);
  assert.equal(b.receive('client', B), 'confirmed');
  const late = open('a');
  late.cancel();
  assert.equal(late.receive('client', A), 'cancelled');
  assert.equal(late.review(), undefined);
  assert.equal(saved, base);
  console.log('Reversed delivery, wrong request, malformed text, resend, cancellation, rejection and byte equality OK');

  for (const next of [{...record, rev: 3}, {...record, through: 4}, undefined]) {
    const waiting = open('a'), pending = open('a'), reviewed = open('a');
    assert.equal(pending.receive('client', A), 'pending');
    assert.equal(reviewed.receive('client', A), 'pending');
    const before = reviewed.review();
    saved = JSON.stringify(next);
    assert.equal(waiting.receive('client', A), 'stale');
    assert.equal(pending.review(), undefined);
    assert.equal(reviewed.confirm(before), undefined);
    saved = base;
    for (const old of [waiting, pending, reviewed]) assert.equal(old.check(), 'stale');
  }
  console.log('Changed version, changed settings and missing target blocked at all three stages');
}
