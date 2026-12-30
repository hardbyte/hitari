'use strict';
const $ = (s, el = document) => el.querySelector(s), $$ = (s, el = document) => [...el.querySelectorAll(s)];
const sec = id => { const el = $('#' + id); return { el, art: $('canvas', el), say: $('.say', el), act: $('.act', el), pres: $$('.code>*', el) }; };
const num = n => n.toLocaleString('en');
const secs = v => v < 1 ? Math.round(v * 1000) + ' ms' : v.toFixed(2) + ' s';

// ---- wordmark and tags: solid colour eaten away in pixels
{
  const edge = flip => {
    const c = document.createElement('canvas'), r = rng(flip ? 5 : 9); c.width = 5; c.height = 13;
    const g = c.getContext('2d');
    for (let y = 0; y < 13; y++) for (let x = 0; x < 5; x++) if (r() < .12 + x * .24) g.fillRect(flip ? 4 - x : x, y, 1, 1);
    const big = document.createElement('canvas'); big.width = 20; big.height = 52;
    const b = big.getContext('2d'); b.imageSmoothingEnabled = false; b.drawImage(c, 0, 0, 20, 52);
    return `url(${big.toDataURL()})`;
  };
  document.documentElement.style.setProperty('--el', edge(false));
  document.documentElement.style.setProperty('--er', edge(true));

  const c = $('#word'), H = 56; let W = 0;
  const drawWord = () => {
    const s = document.createElement('canvas'), g = s.getContext('2d', { willReadFrequently: true }), font = '48px Anton, Impact, sans-serif';
    g.font = font; W = Math.ceil(g.measureText('HITARI').width) + 2; s.width = W; s.height = H; c.width = W * 4; c.height = H * 4;
    g.font = font; g.textBaseline = 'alphabetic'; g.fillStyle = '#fff'; g.fillText('HITARI', 1, 54);
    // the macron of the long i, which the font's small file leaves out
    const x0 = 1 + g.measureText('H').width, x1 = 1 + g.measureText('HI').width; g.fillRect(x0 + 1, 4, x1 - x0 - 1, 5);
    const img = g.getImageData(0, 0, W, H), d = img.data, r = rng(21);
    const cell = 7, grid = Array.from({ length: 40 * 10 }, r);
    const noise = (x, y) => { const X = x / cell | 0, Y = y / cell | 0, u = ease(x / cell - X), v = ease(y / cell - Y), at = (i, j) => grid[(Y + j) * 40 + X + i];
      return (at(0, 0) * (1 - u) + at(1, 0) * u) * (1 - v) + (at(0, 1) * (1 - u) + at(1, 1) * u) * v; };
    for (let y = 0; y < H; y++) for (let x = 0; x < W; x++) {
      const i = (y * W + x) * 4, depth = y < 11 ? -1 : x / W * .15 + (y / H) ** 3 * .2;   // worn away to the right and down
      const on = d[i + 3] > 110 && noise(x, y) * .75 + r() * .25 > depth + .08;
      [d[i], d[i + 1], d[i + 2]] = INKS[y < 11 ? 0 : 2]; d[i + 3] = on ? 255 : 0;
    }
    g.putImageData(img, 0, 0);
    const o = c.getContext('2d'); o.clearRect(0, 0, c.width, c.height); o.imageSmoothingEnabled = false; o.drawImage(s, 0, 0, c.width, c.height);
  };
  drawWord(); document.fonts?.load('48px Anton').then(drawWord, () => {});
}

// ---- code colouring
{
  const esc = s => s.replace(/[&<>"]/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' })[c]);
  const RS = /(\/\/.*)|("(?:[^"\\]|\\.)*")|\b(use|fn|let|mut|async|await|for|in|if|return|pub|struct|impl|dyn|move|Ok|Err|Some)\b|(#\[[^\]\n]*\]|[a-z_]+!)|([{}()[\];,:&<>|.?=]+)/g;
  const YM = /(#.*)|(\{[^}\n]*\})|([\w-]+(?=:))|(\u0000)|(^\s*-|:)/gm;
  const SH = /(#.*)|("[^"]*")|(^\s*(?:cargo|curl|docker|git|helm|kubectl|cd|demo\/local\.sh)\b)|((?<=\s)--?[\w-]+)|(\\$)/gm;
  const PY = /(#.*)|("[^"]*")|\b(from|import|def|return|as|with)\b|(\u0000)|([().,=]+)/g;
  for (const p of $$('pre:not(.term)')) {
    const src = p.textContent, re = { yaml: YM, sh: SH, py: PY }[p.dataset.lang] || RS;
    p.dataset.src = src;
    let out = '', at = 0;
    for (const m of src.matchAll(re)) { out += esc(src.slice(at, m.index)) + `<span class="${m[1] ? 'c' : m[2] ? 's' : m[3] || m[4] ? 'k' : 'p'}">${esc(m[0])}</span>`; at = m.index + m[0].length; }
    out += esc(src.slice(at));
    p.innerHTML = out.split('\n').map(l => `<span class="ln">${l}</span>`).join('\n');
    p.tabIndex = 0;
  }
}
const light = (pre, lines, bad) => $$('.ln', pre).forEach((l, i) => { l.classList.toggle('on', lines.includes(i)); l.classList.toggle('bad', !!bad); });

// ---- tabs
function tabs(list, pick) {
  const all = $$('button', list);
  const set = (i, first) => { all.forEach((b, j) => { b.setAttribute('aria-selected', i === j); b.tabIndex = i === j ? 0 : -1; }); pick(i, first); };
  all.forEach((b, i) => b.addEventListener('click', () => set(i)));
  list.addEventListener('keydown', e => {
    const step = { ArrowRight: 1, ArrowLeft: -1 }[e.key]; if (!step) return;
    e.preventDefault(); const i = (all.indexOf(document.activeElement) + step + all.length) % all.length; set(i); all[i].focus();
  });
  set(+list.dataset.at || 0, true);
}
const show = (els, i) => els.forEach((e, j) => e.hidden = i !== j);
tabs($('#install>.bar>.tabs'), i => show($$('#install>.steps'), i));
tabs($('[data-for=library]'), i => show($$('#library>div'), i));
for (const b of $$('.copy')) b.addEventListener('click', async () => {
  const src = b.parentElement.querySelector('pre')?.dataset.src ?? $('.prompt', b.parentElement).textContent;
  try { await navigator.clipboard.writeText(src); b.textContent = 'copied'; } catch { b.textContent = 'select it'; }
  setTimeout(() => b.textContent = 'copy', 1600);
});

// ---- the river
{
  let want = 2, L = 2, drawn;
  const NOTE = ['keeps 20 of 400. you know that it failed, and nothing about why.', 'keeps 60 of 400. you know that it failed, and what looked odd before that.', 'keeps 140 of 400. what happened, without how. the usual choice.', 'keeps 260 of 400. how it happened, step by step.', 'keeps all 400. nothing is lost, and nothing stands out.'];
  const SAY = ['weight 4 is negative', 'price cache is stale', 'GET /stones 148 ms', 'weight_of 12 ms', 'cache miss stone:4'];
  const geo = (w, h) => w > 1000 ? { x: Math.max(w * .8, w / 2 + 340), R: Math.min(190, w * .145), y: h * .48, sea: h - 120, top: -20 } : w > 760 ? { x: w * .68, R: w * .2, y: h * .8, sea: h - 70, top: h * .62 } : { x: w * .5, R: w * .35, y: h * .5, sea: h - 80, top: 6 };
  const sieve = sifter({ rate: 22, stay: 6 });
  const s = scene($('#river'), { ambient: true,
    draw(g, w, h, t, clock) {
      const { x, y, R, sea, top } = geo(w, h); const m = L = want;
      stars(g, w, sea - 60, clock); hills(g, w, sea, w > 760 ? 90 : 130); water(g, w, sea, h, clock);
      const geo2 = { x, y: y + 30, R, top, sea, size: w > 760 ? 1 : .8, meshes: [{ dy: 0, hole: HOLE[m] }] };
      if (!still) sieve.run(clock, geo2); else if (drawn !== m + w) { drawn = m + w; sieve.run(clock, geo2, 8); }
      sieve.frame(g, geo2); sieve.draw(g, d => d.k ? bone : rust);
      // the menu sits over the top of the scene, so the stones come in below it
      if (w > 1000) { const v = g.createLinearGradient(0, 40, 0, 110); v.addColorStop(0, dark(1)); v.addColorStop(1, dark(0)); g.fillStyle = v; g.fillRect(0, 0, w, 110); }
      sieve.frame(g, geo2, true);
    },
    labels(text, w, h) { const { sea } = geo(w, h), m = Math.round(L), big = w > 760, x = big ? Math.max(48, (w - 964) / 2) : 14, y = big ? sea - 6 : h - 20;
      if (big) SAY.forEach((q, i) => { if (i <= m) text(q, x, y + (i - 4) * 22 + 60, i ? BONE : RUST, 'left', 13); }); else text('just kept: ' + SAY[m], x, y, m ? BONE : RUST, 'left', 13); } });
  const list = $('.mesh .tabs'); list.dataset.at = 2;
  tabs(list, i => { want = i; $('.mesh .hint').textContent = NOTE[i]; s.wake(); });
  scene($('#shore'), { ambient: true, draw(g, w, h, t, clock) { stars(g, w, h * .4, clock, 50); water(g, w, h * .4, h, clock, undefined, 420);
    for (const d of GRAVEL.slice(0, 26)) stone(g, (d.x * w * 1.1 + clock / 60 * (.6 + d.v * .5)) % (w * 1.1) - w * .05, h * (.5 + d.p * .42) + Math.sin(clock / 700 + d.v * 9) * 2, SIZE[d.k] * .8, d.k ? bone : rust, .9, d.v); } });
}

// ---- spans
{
  const S = sec('spans'), ROW = 26;
  // name, depth, start ms, length ms, code lines, note
  const loop = [['GET /stones', 0, 0, 148, [], 'the whole request. nearly all of it is spent in list_stones.'], ['list_stones', 1, 6, 136, [0, 1], 'one attribute on the function makes this span.'], ['all_stones', 2, 8, 14, [2], 'one query for all eight rows. it takes about as long as a query for one row, because most of that time is the trip to the database.'],
    ...Array.from({ length: 8 }, (_, i) => ['weight_of', 2, 25 + i * 14, 12, [3, 4], `query ${i + 1} of 8, one for each stone. each makes its own trip to the database, so a hundred stones would mean a hundred trips.`]), ['to_json', 1, 143, 4, [], 'writing the response.']];
  const join = [['GET /stones', 0, 0, 36, [], 'the same request, four times faster.'], ['list_stones', 1, 6, 24, [0, 1], 'the same function, now with one query inside.'], ['stones_with_weights', 2, 8, 20, [2], 'one join replaces nine queries, so there is one trip and not nine.'], ['to_json', 1, 31, 4, [], 'writing the response.']];
  const slow = r => r[0] === 'weight_of';
  let rows = loop, tab = 0, on = 4;
  const left = w => w > 640 ? 200 : tab ? 176 : 132, span = (r, w) => { const x = left(w), k = (w - x - 64) / 148; return [x + r[2] * k, Math.max(3, r[3] * k)]; };
  const s = scene(S.art, {
    draw(g, w, h, t) {
      const now = ease(t / 1600) * 150;
      g.fillStyle = bone(.4); g.fillRect(0, 8 + on * ROW + ROW - 2, w, PX);
      if (tab) { const x0 = left(w), k = (w - x0 - 64) / 148; g.fillStyle = bone(.7); for (let x = x0 + 36 * k + 70; x < x0 + 148 * k; x += 8) g.fillRect(x, 8 + ROW / 2, 4, PX); g.fillRect(x0 + 148 * k, 14, PX, ROW - 10); }
      rows.forEach((r, i) => { const [x, len] = span(r, w), y = 8 + i * ROW, p = clamp((now - r[2]) / r[3]);
        const ink = slow(r) ? rust : river, a = i === on ? 1 : .8, W = len * p, H = ROW - 7, roll = rng(i * 7 + r[0].length); if (p <= 0) return;
        g.save(); g.beginPath(); g.roundRect(x, y + 3, Math.max(3, W), H, [7, 5, 8, 6].map(q => Math.min(q, W / 2))); g.clip();
        g.fillStyle = rise(g, y + 3, y + 3 + H, a, a * .3, ink); g.fillRect(x, y, W, ROW);
        for (let k = 0; k < len / 7; k++) { const px = x + roll() * len, py = y + 3 + roll() * H; g.fillStyle = roll() < .5 ? dark(.7) : ink(1); g.fillRect(px, py, 2 + roll() * 5, PX); }
        g.restore(); });
    },
    labels(text, w) { rows.forEach((r, i) => { const y = 8 + i * ROW + ROW / 2 - 1, [x, len] = span(r, w);
      text(r[0], r[1] * (w > 640 ? 16 : 8), y, i === on ? BONE : MID, 'left', 13); text(r[3] + ' ms', x + len + 8, y, i === on ? BONE : MID, 'left', 13); });
      if (tab) text('was 148 ms', w - 4, 8 + ROW / 2 - 1 + (w > 640 ? 0 : ROW), MID, 'right', 13); } });
  const pick = i => { on = clamp(i, 0, rows.length - 1); const r = rows[on]; S.say.innerHTML = `<em${slow(r) ? ' class="bad"' : ''}>${r[0]}</em> took ${r[3]} ms. ${r[5]}`; light(S.pres[tab], r[4], slow(r)); s.wake(); };
  S.art.style.height = 16 + loop.length * ROW + 'px'; S.art.style.cursor = 'pointer';
  S.art.addEventListener('click', e => pick((e.offsetY - 8) / ROW | 0));
  S.art.addEventListener('keydown', e => { const d = { ArrowDown: 1, ArrowUp: -1 }[e.key]; if (d) { e.preventDefault(); pick(on + d); } });
  tabs($('.tabs', S.el), i => { tab = i; rows = [loop, join][i]; S.art.style.height = 16 + rows.length * ROW + 'px'; show(S.pres, i); s.play(1700); pick([4, 2][i]); });
}

// ---- context
{
  const S = sec('context'); S.art.style.height = '300px';
  const hex = n => Array.from(crypto.getRandomValues(new Uint8Array(n)), b => b.toString(16).padStart(2, '0')).join('');
  let mode = 0, a, b, span;
  const roll = () => { a = hex(16); span = hex(8); b = mode ? hex(16) : a; };
  roll();
  const SEA = 130, xs = w => { const m = Math.max(62, w * .12); return [m, w - m]; };
  const spot = (w, t) => { const [l, r] = xs(w); return l + (r - l) * ease((t - 500) / 1700); };
  const fall = t => t < 500 ? 78 + 82 * (t / 500) ** 2 : 160 + Math.sin(t / 260) * 5;
  const s = scene(S.art, {
    draw(g, w, h, t, clock) {
      const [l, r] = xs(w), there = t > 2200, R = w > 640 ? 74 : 48;
      stars(g, w, 110, clock, 70); hills(g, w, SEA, 70); water(g, w, SEA, 222, clock, undefined, 560);
      for (const d of GRAVEL.slice(0, 34)) stone(g, (d.x * w * 1.1 + clock / 26 * (.7 + d.v * .4)) % (w * 1.1) - w * .05, SEA + 16 + d.p * 66 + Math.sin(clock / 500 + d.v * 9) * 2, 2 + d.v * 4, bone, .8, d.v);
      for (const [x, y] of [[l, 78], [r, 176]]) { g.fillStyle = bone(.8); g.fillRect(x - R - 14, y, 5, 230 - y); g.fillRect(x + R + 10, y, 5, 230 - y); mesh(g, x, y, R, 12); }
      const X = spot(w, t), Y = there ? 172 : fall(t); const v = .4 + .2 * Math.sin(t / 300); stone(g, X, Y, 15, bone, 1, v);
      // without a propagator the mark washes off on the way
      const mark = mode === 2 ? 1 - ease((t - 700) / 900) : 1; if (mark > 0) { g.fillStyle = rust(mark); g.beginPath(); g.ellipse(X, Y, 15, 15 * (.7 + v * .22), v * 2.4 - 1.2, 0, 7); g.fill(); }
      if (mode < 2) { g.fillStyle = dark(1); g.fillRect(X - 7, Y - 1, 14, 3); }
      rim(g, l, 78, R, 0, 16); rim(g, r, 176, R, 0, 16);
      // the traces this leaves behind
      const m = w * .46, end = w * .54;
      g.fillStyle = across(g, 0, m, 1, .45, rust); g.fillRect(0, 272, m * ease(t / 700), 12);
      if (there) { g.fillStyle = across(g, end, w, 1, .4, mode ? bone : rust); g.fillRect(end, 272, (w - end) * ease((t - 2200) / 600), 12);
        if (mode < 2) for (let x = m; x < end; x += mode ? 8 : 2) { g.fillStyle = mode ? bone(1) : rust(1); g.fillRect(x, 277, mode ? 4 : 2, 2); } }
    },
    labels(text, w, h, t) {
      const [l, r] = xs(w), x = w * .5;
      text('api', l, 34, BONE, 'center'); text('worker', r, 124, BONE, 'center');
      text(mode === 2 ? 'no traceparent' : 'traceparent', x, 52, mode === 2 ? MID : RIVER, 'center', 13);
      if (mode < 2) text(w > 640 ? `00-${a}-${span}-01` : `00-${a.slice(0, 6)}…-${span.slice(0, 4)}…-01`, x, 74, BONE, 'center', 13);
      text('trace ' + a.slice(0, 8), 6, 254, RUST, 'left', 13);
      if (t > 2200) text('trace ' + b.slice(0, 8), w * .54 + 6, 254, mode ? BONE : RUST, 'left', 13);
    } });
  const NOTE = ['<em>one trace.</em> the worker reads the header, so its span joins the caller\'s trace. right for a call that waits for an answer.',
    '<em>two traces, linked.</em> the consumer may run hours later, so it starts afresh and keeps a pointer to the sender. right for queues. <b>parent: None</b> matters: a loop that polls the queue often has a span of its own.',
    '<em class="bad">the mark washes off.</em> the worker starts a new trace, so the story stops at the river. the default propagator does nothing, and no error says so.'];
  const go = () => { roll(); s.play(3000); };
  tabs($('.tabs', S.el), i => { mode = [2, 0, 1][i]; show(S.pres, i); S.say.innerHTML = NOTE[mode]; go(); });
  S.act.addEventListener('click', go);
}

// ---- sampling
{
  const S = sec('sampling'), N = 480, r = rng(42), T = Array.from({ length: N }, () => ({ u: r(), j: r(), k: r(), bad: false, late: false })), slider = $('#ratio');
  for (let bad = 0; bad < 12;) { const d = T[r() * N | 0]; if (!d.bad) { d.bad = true; bad++; } }
  let slow = false; T.filter(d => d.bad).slice(0, 5).forEach(d => d.late = true);
  S.art.style.height = '250px'; let tail = 0;
  // an error that comes after the decision doesn't change it, so chance decides about that trace
  const kept = d => d.u < slider.value / 100 || tail && d.bad && !(slow && d.late);
  const s = scene(S.art, {
    draw(g, w, h) {
      const cols = w > 640 ? 40 : 20, rows = N / cols, cw = w / cols, ch = (h - 12) / rows;
      T.forEach((d, i) => { const x = (i % cols + .5 + (d.j - .5) * .3) * cw, y = 6 + ((i / cols | 0) + .5 + (d.k - .5) * .25) * ch, R = Math.min(cw, ch * 1.2) * (.3 + d.j * .1), ink = d.bad ? rust : bone;
        if (kept(d)) stone(g, x, y, R, ink, 1, d.k);
        else if (d.bad) { g.strokeStyle = rust(1); g.lineWidth = 2; g.beginPath(); g.ellipse(x, y, R, R * .85, 0, 0, 7); g.stroke(); }
        else stone(g, x, y, R, bone, .2, d.k); });
    } });
  const tell = () => {
    const all = T.filter(kept), bad = all.filter(d => d.bad).length, p = +slider.value;
    $('output', S.el).textContent = p + '%';
    const f = S.pres[tail]; $$('.ln', f).forEach(l => { if (/RatioBased|sampling_percentage/.test(l.textContent)) l.innerHTML = l.innerHTML.replace(/\d\.\d\d|(?<=sampling_percentage: )\d+/, tail ? p : (p / 100).toFixed(2)); });
    S.say.innerHTML = `kept ${all.length} of ${N} traces, and <em${bad < 12 ? ' class="bad"' : ''}>${bad} of 12 failures</em>. ` + (tail ? (slow && bad < 12 ? 'five of them failed after more than 10 seconds, when the collector had already decided. ' : 'the collector holds incoming spans for 10 seconds before deciding, and keeps the errors it has seen by then. ') + 'late errors and overloaded collectors can still lose traces.' : bad < 12 ? 'hollow stones are failures you will never see.' : 'every failure made it, at the price of keeping nearly everything.');
    s.wake();
  };
  slider.addEventListener('input', tell);
  S.act.addEventListener('click', () => { slow = !slow; S.act.setAttribute('aria-pressed', slow); S.act.textContent = slow ? 'let them fail at once' : 'delay some failures'; tell(); });
  tabs($('.tabs', S.el), i => { tail = i; S.act.hidden = !i; show(S.pres, i); tell(); });
}

// ---- histograms
{
  const S = sec('buckets'); S.art.style.height = '290px';
  const B = [[0, 5, 10, 25, 50, 75, 100, 250, 500, 750, 1000, 2500, 5000, 7500, 10000], [.005, .01, .025, .05, .075, .1, .25, .5, .75, 1, 2.5, 5, 7.5, 10]];
  const r = rng(11), gauss = () => Math.sqrt(-2 * Math.log(1 - r())) * Math.cos(6.2832 * r());
  const calm = Array.from({ length: 400 }, () => .06 * Math.exp(gauss() * .75));
  let data = calm, mode = 0, storm = false;
  const fill = b => { const n = Array(b.length + 1).fill(0); for (const v of data) { const i = b.findIndex(x => v <= x); n[i < 0 ? b.length : i]++; } return n; };
  // the same linear interpolation as Prometheus' histogram_quantile
  const guess = (b, n) => { const rank = .95 * data.length; let c = 0; for (let i = 0; i < n.length; i++) { if (c + n[i] >= rank) { if (i === b.length) return [b[i - 1], i]; const lo = i ? b[i - 1] : 0; return [lo + (b[i] - lo) * (rank - c) / n[i], i]; } c += n[i]; } };
  const real = () => [...data].sort((x, y) => x - y)[Math.ceil(.95 * data.length) - 1];
  const s = scene(S.art, {
    draw(g, w, h, t, clock) {
      const n = fill(B[mode]), top = Math.max(...n), cw = w / n.length, base = h - 56, b = B[mode], late = real();
      const trays = n.map(() => []); for (const v of data) { const i = b.findIndex(x => v <= x); trays[i < 0 ? b.length : i].push(v > late); }
      const step = Math.min(11, Math.sqrt((cw - 8) * (base - 40) / top)), per = Math.max(1, Math.floor((cw - 8) / step)), q = rng(5);
      n.forEach((v, i) => { g.fillStyle = bone(.5); g.fillRect(i * cw, base - 26, PX, 26); const x0 = i * cw + (cw - per * step) / 2 + step / 2;
        for (let k = 0; k < v; k++) { const land = base - step / 2 - (k / per | 0) * step, p = clamp((t - 500 * k / top - i * 20) / 420), z = q(); if (p > 0) stone(g, x0 + (k % per) * step + (z - .5) * step * .3, land * p * p - 10 * (1 - p), step * .52, trays[i][k] ? rust : bone, trays[i][k] ? 1 : .45 + z * .45, z); } });
      g.fillStyle = bone(1); g.fillRect(w - PX, base - 26, PX, 26); g.fillRect(0, base, w, PX);
    },
    labels(text, w, h) {
      const b = B[mode], n = fill(b), top = Math.max(...n), cw = w / n.length, step = Math.min(11, Math.sqrt((cw - 8) * (h - 96) / top)), per = Math.max(1, Math.floor((cw - 8) / step)), skip = cw < 44 ? 3 : 1;
      n.forEach((v, i) => { const x = (i + .5) * cw, l = i < b.length ? String(b[i] >= 1000 ? b[i] / 1000 + 'k' : b[i]).replace(/^0\./, '.') : '';
        if (l && i % skip === (mode || skip === 1 ? 0 : 1)) text(l, Math.max((i + 1) * cw, 14), h - 38, MID, 'center', 13);
        if (v && (skip === 1 || v === top)) text(num(v), x, Math.max(12, h - 56 - Math.ceil(v / per) * step - 14), BONE, 'center', 13); });
      text('seconds', w - 6, h - 14, MID, 'right', 13);
      // say what the empty trays are, as they look like a mistake
      if (!mode) { const x = w > 640 ? 3 * cw : 5 * cw; (w > 640 ? ['every request took less than 5 seconds, so they are all in here.', 'fast and slow look the same.', '', 'the other trays wait for requests of up to 10,000 seconds.', 'that is almost three hours.'] : ['all under 5 seconds,', 'so all in one tray.', '', 'the rest wait for up', 'to 10,000 seconds.']).forEach((q, i) => q && text(q, x, 62 + i * 22, i < 3 ? BONE : MID, 'left', 13)); }
    } });
  const tell = () => { const b = B[mode], [p] = guess(b, fill(b)), q = real();
    S.say.innerHTML = `the real p95 is ${secs(q)}. the histogram says <em${mode ? '' : ' class="bad"'}>${secs(p)}</em>. ` + (mode ? 'the slow end has trays of its own, so you can see it and alert on it.' : storm ? 'you made 60 requests slow, and the answer did not move.' : 'it can only guess, because fast and slow are in one tray. add slow requests and see what changes.'); s.play(1200); };
  S.act.addEventListener('click', () => { storm = !storm; data = storm ? [...calm, ...Array.from({ length: 60 }, () => 1.1 + r() * 1.2)].sort((x, y) => x * 7919 % 1 - y * 7919 % 1) : calm; S.act.textContent = storm ? 'take them away' : 'add slow requests'; tell(); });
  tabs($('.tabs', S.el), i => { mode = i; show(S.pres, i); tell(); });
}

// ---- cardinality
{
  const S = sec('cardinality'), LIMIT = 2000, btn = $$('.toggles button', S.el); S.art.style.height = '310px';
  const ATTR = ['KeyValue::new("http.request.method", "GET"),', 'KeyValue::new("http.route", "/stones/{id}"),', 'KeyValue::new("http.response.status_code", 200),', 'KeyValue::new("user.id", user_id),'];
  let total = 48;
  const s = scene(S.art, {
    draw(g, w, h, t, clock) {
      const cols = w > 640 ? 80 : 40, rows = LIMIT / cols, big = w > 640, W = w * (big ? .76 : .8), H = h - 34, cw = (W - 12) / cols, ch = (H - 12) / rows, over = total > LIMIT;
      g.fillStyle = rise(g, 0, H, 1, .5); g.fillRect(0, 0, W, H); g.fillStyle = dark(1); g.fillRect(5, 5, W - 10, H - 10);
      const n = Math.min(LIMIT, total) * ease(t / 900);
      for (let i = 0; i < LIMIT; i++) { const x = 6 + ((i / rows | 0) + .5) * cw, y = 6 + (i % rows + .5) * ch, z = (i * 7919 % 97) / 97;
        if (i < n) stone(g, x, y, Math.min(cw, ch) * .46, bone, .5 + z * .5, z); else if (!(i % 5) && !((i / rows | 0) % 4)) { g.fillStyle = bone(.4); g.fillRect(x, y, PX, PX); } }
      for (let i = 1; i < 5; i++) { g.fillStyle = bone(.7); g.fillRect(4, 5 + i * (H - 10) / 5 - 1, W - 8, PX); }
      g.fillStyle = bone(.8); g.fillRect(0, h - 6, w, PX);
      if (over) { const r = rng(4), room = w - W - 14, base = h - 8, all = 330, show = still ? all : clamp((t - 900) / 6500) * all;
        for (let i = 0; i < show; i++) { const q = i / all, high = big ? 170 : 210, u = r() + r() - 1, x = W + 12 + room / 2 + u * room / 2, land = base - q * high * (1 - Math.abs(u)) - 3, p = still ? 1 : clamp((show - i) / 14); stone(g, x, land * p * p, 4 + r() * 3, rust, .6 + r() * .4, r()); } }
    } });
  const tell = first => {
    const on = btn.map(b => b.getAttribute('aria-pressed') === 'true'); total = btn.reduce((p, b, i) => p * (on[i] ? +b.dataset.n : 1), 1);
    const sum = btn.filter((_, i) => on[i]).map(b => b.dataset.n).join(' × ') || '1';
    S.say.innerHTML = `${sum} = <em${total > LIMIT ? ' class="bad"' : ''}>${num(total)} time series</em>, if every combination turns up. ` + (total > LIMIT ? 'the first 2,000 keep their attributes. everything after them is counted under <b>otel.metric.overflow</b>. put a user id on the span instead.' : 'plenty of room.');
    const p = S.pres[0]; const lines = ['requests.add(1, &[', ...ATTR.filter((_, i) => on[i]).map(x => '    ' + x), ']);'];
    p.innerHTML = lines.map(l => `<span class="ln">${l.replace(/&/g, '&amp;').replace(/("[^"]*")/g, '<span class="s">$1</span>')}</span>`).join('\n');
    if (on[3]) light(p, [lines.length - 2], true);
    s.play(total > LIMIT ? 8000 : 1000);
  };
  btn.forEach(b => b.addEventListener('click', () => { b.setAttribute('aria-pressed', b.getAttribute('aria-pressed') !== 'true'); tell(); })); tell();
}

// ---- logs
{
  const S = sec('logs'), box = $('#lines');
  const T = { a: ['7c1e09d2', 'GET /stones', 'finished in 12 ms. nothing to see here.'], b: ['e40b77af', 'POST /orders', 'waited 786 ms for a price, and the stone was sold in the meantime. no single line says that.'], c: ['19fd3c56', 'GET /prices', 'was slow, and it was holding up the other request.'] };
  const L = [['.102', 'INFO', 'request started', 'b'], ['.104', 'INFO', 'request started', 'c'], ['.107', 'INFO', 'request started', 'a'], ['.111', 'INFO', 'waiting for a price', 'b'], ['.119', 'INFO', 'sent 8 stones', 'a'], ['.140', 'WARN', 'price cache is stale, fetching', 'c'], ['.892', 'INFO', 'prices ready', 'c'], ['.897', 'INFO', 'got a price, placing the order', 'b'], ['.903', 'ERROR', 'stone 4 is already sold', 'b']];
  box.innerHTML = L.map((l, i) => `<button data-t="${l[3]}" class="${l[1] === 'ERROR' ? 'bad' : ''}"><span>08:14:02${l[0]}</span><span>${l[1]}</span><span>${l[2]}</span><span>${T[l[3]][0]}</span></button>`).join('');
  // the longest wait of each request: the line it starts at, and its label
  const WAIT = { a: null, b: [3, '786 ms'], c: [5, '752 ms'] };
  const SHORT = ['started', 'started', 'started', 'waiting', 'sent', 'stale', 'ready', 'got a price', 'sold'];
  const r = rng(23), bed = L.map(() => ({ y: r(), v: r(), p: r() * 7 })), mine = t => L.map((l, i) => i).filter(i => L[i][3] === t);
  S.art.style.height = '250px'; S.art.style.cursor = 'pointer';
  let now = null, was = null, at = [];
  const line = (x, w) => 62 + 26 * Math.sin(Math.PI * x / w);
  const s = scene(S.art, { ambient: true,
    draw(g, w, h, t, clock) {
      const sea = 138, cw = w / L.length, sz = w > 640 ? 13 : 9;
      stars(g, w, 100, clock, 70); hills(g, w, sea, 70); water(g, w, sea, h, clock, undefined, 640);
      const on = mine(now); let end = 0;
      at = L.map((l, i) => {
        const d = bed[i], x = (i + .5) * cw, low = sea + 26 + d.y * (h - sea - 52) + Math.sin(clock / 600 + d.p) * 3, k = on.indexOf(i);
        const up = k >= 0 ? ease((t - 250 - k * 260) / 600) : l[3] === was ? 1 - ease(t / 450) : 0;
        if (k >= 0 && up > .02) end = k === on.length - 1 ? x + (w - x) * ease((t - 850 - k * 260) / 400) : x;
        return [x, low + (line(x, w) - low) * up, up];
      });
      g.fillStyle = bone(1); for (let x = 0; x < end; x += PX) g.fillRect(x, line(x, w), PX, PX);
      L.forEach((l, i) => { const [x, y, up] = at[i]; stone(g, x, y, sz * (1 + up * .15), l[1] === 'ERROR' ? rust : bone, up > 0 ? 1 : .8, bed[i].v); });
    },
    labels(text, w, h, t) {
      const on = mine(now), big = w > 640, gap = WAIT[now];
      text('trace ' + T[now][0], 6, 18, RIVER, 'left', 13);
      if (t < 900 + on.length * 260) return;
      for (const i of on) { const bad = L[i][1] === 'ERROR'; if (big || bad) text(SHORT[i], Math.min(at[i][0], w - 48), at[i][1] + 30, bad ? RUST : MID, 'center', 13); }
      if (gap) { const x = (at[gap[0]][0] + at[on[on.indexOf(gap[0]) + 1]][0]) / 2; text(gap[1], x, line(x, w) - 20, BONE, 'center', 13); }
    } });
  const pick = t => { $$('button', box).forEach(b => { b.classList.toggle('off', b.dataset.t !== t); b.classList.toggle('on', b.dataset.t === t); b.setAttribute('aria-pressed', b.dataset.t === t); });
    S.say.innerHTML = `trace <em>${T[t][0]}</em>, ${T[t][1]}. it ${T[t][2]}`; was = now === t ? null : now; now = t; s.play(2500); };
  S.art.addEventListener('click', e => { const far = at.map(([x, y]) => Math.hypot(x - e.offsetX, y - e.offsetY)), i = far.indexOf(Math.min(...far)); if (i >= 0) pick(L[i][3]); });
  box.addEventListener('click', e => { const b = e.target.closest('button'); if (b) pick(b.dataset.t); }); pick('b');
  let once = false; const seen = new IntersectionObserver(e => { if (!once && e[0].isIntersecting) { once = true; was = null; s.play(2500); } }, { threshold: .7 }); seen.observe(S.art);
}

// ---- live levels
{
  const S = sec('levels'); S.art.style.height = '400px'; let mode = 0, drawn;
  const sieve = sifter({ rate: 17, start: 60 });
  // the restart loses what is on the sieve. the override runs from 1.5 s to 11.5 s, which stands for 20 minutes
  const phase = t => mode ? (t < 1500 || t > 11500 ? 'info' : 'one') : t < 1500 ? 'info' : t < 3300 ? 'down' : 'all';
  const KEEP = { info: d => d.k < 3, one: d => d.k < 3 || d.k === 3 && d.who, all: d => d.k < 4, down: () => false };
  const count = p => GRAVEL.filter(KEEP[p]).length;
  const s = scene(S.art, { ambient: true,
    draw(g, w, h, t, clock) {
      const p = phase(still ? 5000 : t), sea = h - 84, size = w > 640 ? 1 : .8;
      // the restart takes the sieve away. the override adds a finer mesh that stops only customer 42
      const meshes = p === 'down' ? [] : [{ dy: 0, hole: HOLE[p === 'all' ? 3 : 2] }]; if (p === 'one') meshes.push({ dy: 40, hole: HOLE[3], only: d => d.who, ink: rust });
      const geo = { x: w * .5, y: 170, R: Math.min(230, w * .38), top: -20, sea, size, meshes };
      if (!still) sieve.run(clock, geo); else if (drawn !== mode + w) { drawn = mode + w; sieve.run(clock, geo, 8); }
      stars(g, w, sea - 40, clock, 90); hills(g, w, sea, 90); water(g, w, sea, h, clock, undefined, 700);
      if (meshes.length) sieve.frame(g, geo); sieve.draw(g, d => d.who ? rust : bone); if (meshes.length) sieve.frame(g, geo, true);
    },
    labels(text, w, h, t) {
      const p = phase(still ? 5000 : t), left = Math.ceil((11500 - t) / 500);
      text({ info: 'mesh: info', down: 'restarting', all: 'mesh: debug, for everyone', one: 'mesh: info' }[p], 6, 18, BONE, 'left', 13);
      text({ info: mode && t > 2000 ? 'back by itself' : '', down: 'nothing is kept', all: 'until someone remembers', one: `${clamp(left, 1, 20)}m left` }[p], w - 6, w > 640 ? 18 : 42, MID, 'right', 13);
      if (p === 'one') text(w > 640 ? 'a second mesh: debug, only for customer 42' : 'second mesh: debug, only for 42', w / 2, 236, RUST, 'center', 13);
      text(`keeps ${count(p)} of ${GRAVEL.length} stones`, w / 2, h - 18, BONE, 'center', 13);
    } });
  const NOTE = [`<em class="bad">the pod you were watching is gone,</em> and the bug may be too. now every customer's debug lines are kept: ${count('all')} stones in place of ${count('info')}.`,
    `<em>the pod keeps running.</em> a finer mesh goes under the first one, and it stops only customer 42: ${count('one')} stones in place of ${count('info')}. after 20 minutes it goes back to info, with nobody to remind.`];
  tabs($('.tabs', S.el), i => { mode = i; show(S.pres, i); S.say.innerHTML = NOTE[i]; s.play(1); });
  S.act.addEventListener('click', () => s.play(1));
  let once = false; const seen = new IntersectionObserver(e => { if (!once && e[0].isIntersecting) { once = true; s.play(1); } }, { threshold: .7 }); seen.observe(S.art);
}

// ---- an incident
{
  const S = sec('incident'), ask = { module: $('#module'), level: $('#level'), customer: $('#customer'), time: $('#time') }, setB = $('#set'), away = $('#away'), term = $('#term'), tail = $('#tail');
  S.art.style.height = '330px';
  const PODS = ['quarry-7d9f-4kx2', 'quarry-7d9f-b8wn', 'quarry-7d9f-zq5c'], YES = [700, 2100, 1300], END = 15000, NAME = 'quarry-x7k2p';
  const FLAG = { weights: 'quarry::weights=', prices: 'quarry::prices=', '': '' };
  // run is the level that was set last, and what it did
  let run = null, drawn;
  const now = () => run ? run.over ? END : run.skip ?? performance.now() - run.at : 0;
  // An outage stops delivery, but the local expiry clock keeps running.
  const confirmed = i => (run.stoppedAt ?? now()) > YES[i];
  const on = i => !!run && !run.over && confirmed(i);
  const about = (module, customer) => (!run.module || run.module === module) && (!run.customer || run.customer === customer);
  const left = () => { const m = run.time * (1 - now() / END); return m > 1 ? Math.ceil(m) + 'm left' : 'a few seconds left'; };
  const command = o => `$ kubectl hitari set quarry --logs ${FLAG[o.module]}${o.level}` + (o.customer ? ` \\\n    --when 'customer.id == "${o.customer}"'` : '') + ` --for ${o.time === 60 ? '1h' : o.time + 'm'}`;
  const chosen = () => ({ module: ask.module.value, level: ask.level.value, customer: ask.customer.value, time: +ask.time.value });

  // the logs. customer 42's stones go on scale 3
  const r = rng(77), pick = a => a[r() * a.length | 0];
  const write = (pod, level, customer, text) => {
    const row = document.createElement('p'), add = (s, c) => { const e = document.createElement('span'); e.textContent = s; if (c) e.className = c; row.append(e, ' '); };
    if (customer === '42') row.className = 'who'; if (level !== 'info') row.classList.add('extra');
    add(PODS[pod].slice(-4)); add(level.padEnd(5)); add(customer); add(text); tail.append(row); while (tail.children.length > 60) tail.firstChild.remove(); tail.scrollTop = tail.scrollHeight;
  };
  const request = () => {
    const pod = r() * 3 | 0, customer = pick(['41', '42', '43']), scale = customer === '42' ? 3 : 1 + (r() * 2 | 0), raw = 700 + (r() * 90 | 0), tare = scale === 3 ? 816 : 12;
    const extra = (module, level, text) => {
      if (!on(pod) || !about(module, customer) || (level === 'trace' && run.level !== 'trace')) return false;
      write(pod, level, customer, `${module}: ${text}`);
      run.added++;
      return true;
    };
    extra('http', 'debug', 'reused a connection'); extra('http', 'trace', 'read 312 bytes');
    extra('weights', 'trace', `scale=${scale} is steady after ${2 + (r() * 4 | 0)} reads`);
    const logged = extra('weights', 'debug', `Calculating weight scale=${scale} raw=${raw} tare=${tare}`);
    if (logged && customer === '42') run.evidence = { raw, tare, row: tail.lastElementChild };
    write(pod, 'info', customer, `weights: weighed a stone, ${raw - tare} g`);
    extra('prices', 'debug', 'price list 2026-12, from the cache');
  };

  const says = () => {
    const count = PODS.filter((_, i) => confirmed(i)).length;
    if (!count) return 'the control service stopped before any pod confirmed. all three stayed at info. try again.';
    const end = run.stoppedAt == null ? ' every pod is back at info, and none was restarted.'
      : count === 3 ? ' the control service was gone, and every pod still ended it on time.'
      : ` only ${count} of 3 pods confirmed before the outage. the override still expired on time.`;
    const n = run.added === 1 ? '1 extra line' : `${num(run.added)} extra lines`;
    if (run.evidence) {
      const { raw, tare } = run.evidence;
      return (run.module && run.customer
        ? `<em>found it, in ${n}.</em> scale 3 measured ${raw} g. subtracting the tare of ${tare} g gave ${raw - tare} g.`
        : `<em>it is in there,</em> somewhere in ${n}. now try it with only customer 42 and quarry::weights.`) + end;
    }
    if (about('weights', '42')) return `${n}, but no weight calculation for customer 42 came through. try again.` + end;
    return (run.module === 'prices' ? `${n}, and nothing about weights. try another module.` : `${n}. try the customer who complained.`) + end;
  };
  let told = '';
  const tell = () => {
    let out = command(run || chosen());
    if (run) {
      const n = PODS.filter((_, i) => confirmed(i)).length;
      out += `\nMade ${NAME}. End it early with: kubectl hitari end ${NAME}`;
      for (let i = 1; i <= n; i++) out += `\nActive: in force on ${i} of 3 instances`;
      if (n === 3 && run.added) { run.first ??= [run.added, run.time - 1]; out += `\nSo far it added ${run.first[0]} log record${run.first[0] === 1 ? '' : 's'}.\nIt ends in ${run.first[1]}m 51s.`; }
    }
    if (out !== told) { term.textContent = told = out; term.scrollTop = term.scrollHeight; }
  };
  const finish = () => {
    run.over = true;
    setB.textContent = 'set it again';
    away.disabled = true;
    if (run.module && run.customer) run.evidence?.row.classList.add('diagnosis');
    S.say.innerHTML = says();
    tell(); s.wake();
  };
  const begin = () => {
    tail.replaceChildren();
    run = { ...chosen(), at: performance.now(), added: 0, after: 0 }; away.disabled = false; away.textContent = 'stop the control service'; setB.textContent = still ? 'let the time pass' : 'set it again'; S.say.textContent = '';
    if (still) { run.skip = END / 2; for (let i = 0; i < 12; i++) request(); }
    tell(); s.play(1);
  };
  setB.addEventListener('click', () => still && run && !run.over ? finish() : begin());
  away.addEventListener('click', () => { run.stoppedAt = now(); tell(); away.disabled = true; away.textContent = 'control service stopped'; s.wake(); });
  for (const e of Object.values(ask)) e.addEventListener('change', () => { if (run?.over) run = null; tell(); });

  const customer = d => String(41 + (d.p * 997 | 0) % 3), module = d => (d.v * 991 | 0) % 3 ? 'weights' : 'prices';
  const sieves = PODS.map((_, i) => sifter({ rate: 8, start: 50 + i * 90, stay: 7 }));
  const s = scene(S.art, { ambient: true,
    draw(g, w, h, t, clock) {
      const sea = h - 62, big = w > 760, size = big ? .8 : .45, key = [w, run && [run.at, run.over]].join();
      stars(g, w, sea - 40, clock, 90); hills(g, w, sea, 80); water(g, w, sea, h, clock, undefined, 600);
      sieves.forEach((sieve, i) => {
        const meshes = [{ dy: 0, hole: HOLE[2] }];
        if (on(i)) meshes.push({ dy: big ? 34 : 24, hole: HOLE[run.level === 'trace' ? 4 : 3], only: d => d.k > 2 && about(module(d), customer(d)), ink: run.customer === '42' ? rust : bone });
        const geo = { x: w * (i * 2 + 1) / 6, y: 160, R: Math.min(120, w * .14), top: 62, sea, size, meshes };
        if (!still) sieve.run(clock, geo); else if (drawn !== key) sieve.run(clock, geo, 8);
        sieve.frame(g, geo); sieve.draw(g, d => customer(d) === '42' ? rust : bone); sieve.frame(g, geo, true);
      });
      drawn = key;
    },
    labels(text, w, h) {
      const big = w > 760;
      PODS.forEach((p, i) => { const x = w * (i * 2 + 1) / 6, asked = run && !run.over && run.stoppedAt == null && !on(i);
        text(big ? p : p.slice(-4), x, 16, BONE, 'center', 13);
        text(asked ? 'asking' : on(i) ? (big ? `confirmed: ${run.level}, ${left()}` : left()) : run?.over && confirmed(i) ? 'back at info' : 'at info', x, 40, on(i) ? RIVER : MID, 'center', 13); });
      if (run?.stoppedAt != null) text(run.over ? 'the control service is still gone' : 'the control service is gone', w / 2, h - 18, MID, 'center', 13);
    } });

  for (let i = 0; i < 12; i++) request();
  tell();
  if (!still) {
    let seen = false; new IntersectionObserver(e => { seen = e[e.length - 1].isIntersecting; }).observe(S.el);
    // requests go on out of view while a level is set, as the end of it sums up what it brought to light.
    // they stop soon after the end, so that what the level brought to light stays in view
    let next = 0;
    setInterval(() => {
      if (run && !run.over) { tell(); if (now() >= END) finish(); }
      if ((run && !run.over || seen && !document.hidden) && performance.now() > next && !(run?.over && run.after++ > 3)) { request(); next = performance.now() + 420; }
    }, 120);
  }
}

// ---- shutdown
{
  const S = sec('shutdown'); S.art.style.height = '310px'; let safe = 0;
  const N = 20, END = 5400, EXIT = 1300, r = rng(17), P = Array.from({ length: N }, () => ({ x: r(), v: r(), z: r() }));
  const s = scene(S.art, {
    draw(g, w, h, t, clock) {
      const big = w > 640, sea = h - 92, bank = w * (big ? .62 : .56), x = w * (big ? .3 : .27), R = big ? 128 : 82, y = 128, sz = big ? 10 : 7, gone = !safe && t > EXIT;
      stars(g, w, sea - 40, clock, 90); hills(g, w, sea, 110); water(g, w, sea, h, clock, undefined, 600);
      g.fillStyle = rise(g, sea - 34, h, .75, .1); g.beginPath(); g.moveTo(bank - 26, h); g.quadraticCurveTo(bank - 6, sea - 34, bank + 22, sea - 34); g.lineTo(w, sea - 34); g.lineTo(w, h); g.fill();
      const drop = gone ? clamp((t - EXIT) / 1500) : 0, tilt = gone ? .95 * ease(drop * 1.6) : safe ? .24 * ease((t - 500) / 500) * (1 - ease((t - 3600) / 500)) : 0, sy = y + drop * drop * 150;
      for (const d of [-1, 1]) { g.fillStyle = bone(gone ? .35 : .85); g.fillRect(x + d * (R + 14) - 3, y, 6, h - y); }
      if (sy < sea + 40) mesh(g, x, sy, R, 12, tilt);
      const roll = safe ? ease((t - 3900) / 1400) * w * .5 : 0, cx = w * (big ? .8 : .8) + roll, cy = sea - 60, cw = big ? 62 : 42;
      const put = [];
      P.forEach((d, i) => { const px = x + (d.x - .5) * R * 1.4, py = y + (d.v - .5) * R * .3 - 4; let X = px, Y = py, a = 1;
        if (safe) { const p = ease((t - 900 - i * 115) / 620), tx = cx + ((i % 5) - 2) * (cw / 3), ty = cy - 14 - (i / 5 | 0) * sz * 1.05; X = px + (tx - px) * p; Y = py + (ty - py) * p - Math.sin(p * Math.PI) * 70; }
        else { const p = clamp((t - EXIT - i * 35) / 900), away = Math.max(0, t - EXIT - i * 35 - 900) / 1000; Y = py + (sea + 24 + d.z * 40 - py) * p * p; X = px + away * (90 + d.z * 60); a = clamp(1 - away * .3, 0, 1); if (X > bank - 20) a = 0; if (away) Y += Math.sin(t / 160 + i) * 2; }
        if (a > .02) put.push([X, Y, a, d.z, i === 12]); });
      if (sy < sea + 40 && !gone) rim(g, x, sy, R, tilt, 12);
      for (const [X, Y, a, z, bad] of put) stone(g, X, Y, bad ? sz * 1.2 : sz, bad ? rust : bone, a, z);
      if (sy < sea + 40 && gone) rim(g, x, sy, R, tilt, 12);
      // the cart, drawn over the stones in it
      poly(g, [[cx - cw - 8, cy - 22], [cx + cw + 8, cy - 22], [cx + cw - 6, cy + 12], [cx - cw + 6, cy + 12]], rise(g, cy - 22, cy + 12, .95, .4));
      for (const d of [-1, 1]) { disc(g, cx + d * cw * .58, cy + 15, 12, bone(.95)); disc(g, cx + d * cw * .58, cy + 15, 7, dark(1)); disc(g, cx + d * cw * .58, cy + 15, 2.5, bone(1)); }
    },
    labels(text, w, h, t) {
      const end = safe ? t > 3700 : t > EXIT, x = w * (w > 640 ? .3 : .27); text(end ? 'exited' : 'main()', x, 64, end ? MID : BONE, 'center');
      text('collector', w * .8, 64, MID, 'center');
      const sent = safe ? P.filter((_, i) => t > 900 + i * 115 + 560).length : 0;
      text(`${sent} of 20 exported`, w / 2, 22, safe || !end ? BONE : RUST, 'center');
    } });
  const NOTE = ['<em class="bad">nothing arrives,</em> not even the error. the job looks like it never ran. a provider that only main owns does flush as it drops, so this tends to appear the day someone calls set_tracer_provider.',
    '<em>all 20 arrive.</em> shutdown sends what is queued and waits for the exporter. call it for each provider, and before any process::exit.'];
  tabs($('.tabs', S.el), i => { safe = i; show(S.pres, i); S.say.innerHTML = NOTE[i]; light(S.pres[0], [3], true); light(S.pres[1], [4]); s.play(END); });
  S.act.addEventListener('click', () => s.play(END));
  let once = false; const seen = new IntersectionObserver(e => { if (!once && e[0].isIntersecting) { once = true; s.play(END); } }, { threshold: .7 }); seen.observe(S.art);
}
