// Frozen analysis functions from the handoff experiment, not a tool loader.
import assert from 'node:assert/strict';

// Codex, r2. Keep the original text so --request can reproduce the handoff.
function analyze(points, threshold, through) {
  const observations = new Map();
  for (const point of points) {
    const step = Number(point.step);
    if (!Number.isInteger(step) || step < 1 || step > through) continue;
    observations.set(step, observations.has(step) ? null : point);
  }
  const rows = [];
  let score = 0, start = null, end = null, runStart = null;
  for (let step = 1; step <= through; step++) {
    const point = observations.get(step);
    const reason = point === undefined ? "缺测" : point === null ? "重复观测"
      : !Number.isFinite(point.value) || point.nonFinite !== undefined ? "非有限值" : null;
    const value = reason === null ? point.value : null;
    rows.push({ step, value, reason });
    if (value === null || value < threshold) { runStart = null; continue; }
    if (runStart === null) runStart = step;
    const length = step - runStart + 1;
    if (length > score) {
      score = length;
      start = runStart;
      end = step;
    }
  }
  return { score, start, end, rows };
}

// Pi, r3, after review of overlapping intervals. Drawing code omitted.
const revised = function analyze(points, threshold, through) {
  const observations = new Map();
  for (const point of points) {
    const step = Number(point.step);
    if (!Number.isInteger(step) || step < 1 || step > through) continue;
    observations.set(step, observations.has(step) ? null : point);
  }
  const rows = [];
  let score = 0, start = null, end = null;
  let runStart = null, qualified = 0, hasLow = false, afterLowStart = null, afterLowCount = 0;
  for (let step = 1; step <= through; step++) {
    const point = observations.get(step);
    const reason = point === undefined ? "缺测" : point === null ? "重复观测"
      : !Number.isFinite(point.value) || point.nonFinite !== undefined ? "非有限值" : null;
    const value = reason === null ? point.value : null;
    rows.push({ step, value, reason });
    if (reason !== null) {
      runStart = null; qualified = 0; hasLow = false; afterLowStart = null; afterLowCount = 0;
      continue;
    }
    if (value < threshold) {
      if (runStart === null) continue;
      if (!hasLow) {
        hasLow = true; afterLowStart = null; afterLowCount = 0;
      } else if (afterLowStart === null) {
        runStart = null; qualified = 0; hasLow = false; afterLowCount = 0;
      } else {
        runStart = afterLowStart; qualified = afterLowCount; hasLow = true;
        afterLowStart = null; afterLowCount = 0;
      }
      continue;
    }
    if (runStart === null) {
      runStart = step; qualified = 1; hasLow = false; afterLowStart = null; afterLowCount = 0;
    } else {
      qualified++;
      if (hasLow) {
        if (afterLowStart === null) afterLowStart = step;
        afterLowCount++;
      }
    }
    if (qualified > score) {
      score = qualified;
      start = runStart;
      end = step;
    }
  }
  return { score, start, end, rows };
};

if (process.argv.length === 3 && process.argv[2] === '--request') {
  process.stdout.write(`修改对象：w-demo/t17@2「稳定段」。只交回局部修订提案，不执行、不覆盖。
来源：local-demo / demo / trial / eval/accuracy_pct，每整数步一次。
已保存设置（优先于默认值）：threshold=91%，through=5（含）。
以下为保存版的分析部分；points 含 {step:十进制字符串,value:数字或null,nonFinite?:字符串}，重复记录全保留。
只改所要求的规则及相应说明；保留其他行为、输入输出和原绘图。返回从目标行到 analyze 函数结束的完整文字，宿主保留其余代码。
// w-demo/t17@2
// 从第 1 步到截止步（含），默认门槛 93%、截止第 6 步。唯一有限值且达到门槛的连续步才计分，两端均须达标。缺测、重复、非有限值和低于门槛均中断，低分仍是有效值。按达标步数取最长，同分取最早起点，无达标得 0 分。所有原始观测由宿主保留作为证据。
// 准确率走势与最长达标区间
` + analyze.toString().replaceAll('\r\n', '\n'));
} else {
  assert.equal(process.argv.length, 2, 'Expected no arguments or --request');
  replay();
}

function replay() {
  const point = (step, value) => value === null
    ? {step: String(step), value, nonFinite: 'NaN'}
    : {step: String(step), value};
  const points = [95, 91, 88, 93, 92, 96].map((v, i) => point(i + 1, v));
  const seven = points.toSpliced(3, 0, point(3, 99));
  const eight = seven.toSpliced(6, 0, point(5, 92));
  function check(name, {score, start, end}, expected) {
    assert.deepEqual([score, start, end], expected, name);
    console.log(name, '→', score, start === null ? 'no interval' : `Step ${start}–${end}`);
  }
  check('Initial', analyze(points, 93, 6), [1, 1, 1]);
  check('Saved settings', analyze(points, 91, 5), [2, 1, 2]);
  check('New rule', revised(points, 91, 5), [4, 1, 5]);
  check('Through 6', revised(points, 91, 6), [5, 1, 6]);
  check('Backfill before reopen', revised(seven, 91, 5), [2, 1, 2]);
  const updated = points.slice(0, 5).toSpliced(2, 0, point(2, 91));
  assert.equal(updated.length, 6);
  check('Same input, original rule', analyze(updated, 91, 5), [2, 4, 5]);
  check('Same input, revised rule', revised(updated, 91, 5), [2, 4, 5]);
  check('Copied evidence', revised(seven, 91, 6), [3, 4, 6]);
  check('Reread', revised(eight, 91, 6), [2, 1, 2]);
  const overlap = [91, 90, 91, 90, 91, 91].map((v, i) => point(i + 1, v));
  check('Before allowing one low', analyze(overlap, 91, 6), [2, 5, 6]);
  check('Overlapping intervals', revised(overlap, 91, 6), [3, 3, 6]);
  for (const [raw, reason] of [
    [points.toSpliced(2, 1), '缺测'],
    [points.with(2, point(3, null)), '非有限值'],
    [seven, '重复观测'],
  ]) {
    const result = revised(raw, 91, 6);
    assert.deepEqual(result.rows[2], {step: 3, value: null, reason});
    check(reason, result, [3, 4, 6]);
  }

  // Independent oracle: enumerate all intervals, not a sliding window.
  const samples = [[91], [90], [], [null], [91, 91]];
  for (let n = 0; n < samples.length ** 6; n++) {
    const slots = Array.from({length: 6}, (_, i) => samples[Math.floor(n / samples.length ** i) % samples.length]);
    const raw = slots.flatMap((values, i) => values.map(v => point(i + 1, v)));
    const flags = slots.map(a => a.length === 1 && a[0] !== null ? Number(a[0] >= 91) : null);
    let best = [0, null, null];
    for (let i = 0; i < 6; i++) {
      for (let j = i; j < 6; j++) {
        const span = flags.slice(i, j + 1);
        if (!flags[i] || !flags[j] || span.includes(null)) continue;
        const hits = span.filter(Boolean).length;
        if (span.length - hits <= 1 && hits > best[0]) best = [hits, i + 1, j + 1];
      }
    }
    const {score, start, end} = revised(raw, 91, 6);
    assert.deepEqual([score, start, end], best, JSON.stringify(slots));
  }
  console.log('Checked', samples.length ** 6, 'synthetic six-step sequences');

  // Second experiment. Check the observed answers independently of either Agent:
  // a drop is too large if ANY earlier point in the interval exceeds a later one by > 2.
  const series = values => values.map((value, i) => point(i + 1, value));
  const f1 = series([94, 92, 91, 93, 92, 95]);
  const backfilled = f1.toSpliced(3, 0, point(3, 99));
  check('F1, original rule', analyze(f1, 90, 5), [5, 1, 5]);
  check('F1, limited drawdown', drawdown(f1, 5), [4, 2, 5]);
  check('F1, through 6', drawdown(f1, 6), [5, 2, 6]);
  check('F1, repeated Step', drawdown(backfilled, 6), [3, 4, 6]);
  check('F1, earliest tie', drawdown(backfilled, 5), [2, 1, 2]);
  check('F1, net gain tie', drawdown(backfilled, 5, true), [2, 4, 5]);
  const counterexample = series([96, 95, 93, 94]);
  check('F1, example before revision', analyze(counterexample, 90, 4), [4, 1, 4]);
  check('F1, overlapping starts', drawdown(counterexample, 4), [3, 2, 4]);
  check('F1, original boundary', analyze(series([92, 90]), 90, 2), [2, 1, 2]);
  check('F1, exactly two points', drawdown(series([92, 90]), 2), [2, 1, 2]);
  check('F1, equal gains', drawdown(series([93, 95, 89, 91, 93]), 5, true), [2, 1, 2]);
  check('F1, below threshold', drawdown(series([85, 88, 89]), 3), [0, null, null]);
}

function drawdown(points, through, preferGain = false) {
  const {rows} = analyze(points, 90, through);
  const eligible = [];
  for (let i = 0; i < rows.length; i++) {
    for (let j = i; j < rows.length; j++) {
      const span = rows.slice(i, j + 1);
      if (span.some(p => p.reason !== null || p.value < 90)) continue;
      if (span.some(a => span.some(b => a.step < b.step && a.value - b.value > 2))) continue;
      const gain = preferGain ? rows[j].value - rows[i].value : 0;
      eligible.push({score: span.length, start: i + 1, end: j + 1, gain});
    }
  }
  eligible.sort((a, b) => b.score - a.score || b.gain - a.gain || a.start - b.start);
  return eligible[0] ?? {score: 0, start: null, end: null};
}
