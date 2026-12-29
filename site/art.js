'use strict';
// Scenes are drawn on a small canvas in three channels, green for bone, red
// for rust and blue for the river, then thresholded with an 8x8 Bayer matrix and scaled up.
// Rust marks only what went wrong, or the one request being followed.
// The colours themselves are the custom properties in site.css.
const tone = n => getComputedStyle(document.documentElement).getPropertyValue(n).trim(), bytes = c => [1, 3, 5].map(i => parseInt(c.slice(i, i + 2), 16));
const RUST = tone('--rust'), RIVER = tone('--river'), BONE = tone('--ink'), MID = tone('--mid'), BG = tone('--bg'), INKS = [RUST, BONE, RIVER].map(bytes), PX = 2;
const still = matchMedia('(prefers-reduced-motion: reduce)').matches;
const bone = a => `rgba(0,255,0,${a})`, rust = a => `rgba(255,0,0,${a})`, river = a => `rgba(0,0,255,${a})`, dark = a => `rgba(0,0,0,${a})`;
const clamp = (x, a = 0, b = 1) => Math.min(b, Math.max(a, x));
const ease = x => (x = clamp(x), x * x * (3 - 2 * x));
const rng = s => () => { s = s + 0x6D2B79F5 | 0; let t = Math.imul(s ^ s >>> 15, 1 | s); t = t + Math.imul(t ^ t >>> 7, 61 | t) ^ t; return ((t ^ t >>> 14) >>> 0) / 4294967296; };

const BAYER = (() => {
  let m = [[0]];
  for (let n = 1; n < 8; n *= 2) m = Array.from({ length: n * 2 }, (_, y) => Array.from({ length: n * 2 }, (_, x) =>
    4 * m[y % n][x % n] + [[0, 2], [3, 1]][y / n | 0][x / n | 0]));
  return m.flat().map(v => (v + 1) * 255 / 65);
})();

function scene(canvas, { draw, labels, ambient }) {
  const out = canvas.getContext('2d'), small = document.createElement('canvas');
  const g = small.getContext('2d', { willReadFrequently: true });
  let w = 0, h = 0, dpr = 1, seen = false, until = 0, begun = 0, frame = 0, last = 0;
  function paint(now) {
    if (!w) return;
    const t = still ? 1e9 : now - begun, clock = still ? 4000 : now;
    g.setTransform(1, 0, 0, 1, 0, 0);
    g.globalCompositeOperation = 'source-over';
    g.fillStyle = '#000'; g.fillRect(0, 0, small.width, small.height);
    g.scale(1 / PX, 1 / PX);
    draw(g, w, h, t, clock);
    const img = g.getImageData(0, 0, small.width, small.height), d = img.data, W = small.width;
    for (let i = 0, p = 0; i < d.length; i += 4, p++) {
      const k = BAYER[(p / W & 7) * 8 + (p % W & 7)];
      const ink = INKS[d[i] > k ? 0 : d[i + 1] > k ? 1 : 2];
      if (d[i] > k || d[i + 1] > k || d[i + 2] > k) { d[i] = ink[0]; d[i + 1] = ink[1]; d[i + 2] = ink[2]; d[i + 3] = 255; }
      else d[i + 3] = 0;
    }
    g.setTransform(1, 0, 0, 1, 0, 0);
    g.putImageData(img, 0, 0);
    out.setTransform(1, 0, 0, 1, 0, 0);
    out.clearRect(0, 0, canvas.width, canvas.height);
    out.imageSmoothingEnabled = false;
    out.drawImage(small, 0, 0, small.width * PX * dpr, small.height * PX * dpr);
    out.setTransform(dpr, 0, 0, dpr, 0, 0);
    if (labels) { out.textBaseline = 'middle'; labels(text, w, h, t, clock); }
  }
  function text(s, x, y, color = BONE, align = 'left', size = 14) {
    out.font = `350 ${size}px "Martian Mono", ui-monospace, monospace`;
    if ('fontStretch' in out) out.fontStretch = 'extra-condensed';
    out.textAlign = align; out.fillStyle = color;
    out.lineWidth = 6; out.lineJoin = 'round'; out.strokeStyle = BG;
    const wide = out.measureText(s).width, left = x - (align === 'center' ? wide / 2 : align === 'right' ? wide : 0);
    out.fillStyle = BG; out.fillRect(Math.round(left) - 6, Math.round(y) - 10, Math.round(wide) + 12, 20);
    out.fillStyle = color; out.fillText(s, x, y);
    return out.measureText(s).width;
  }
  function tick(now) {
    frame = 0;
    if (now - last > 30) { last = now; paint(now); }
    if (seen && !still && (ambient || now < until)) frame = requestAnimationFrame(tick); else paint(now);
  }
  const wake = () => { if (!frame) frame = requestAnimationFrame(tick); };
  const sizes = new ResizeObserver(() => {
    w = canvas.clientWidth; h = canvas.clientHeight; dpr = Math.min(2, devicePixelRatio || 1);
    canvas.width = w * dpr; canvas.height = h * dpr;
    small.width = Math.ceil(w / PX); small.height = Math.ceil(h / PX);
    paint(performance.now());
  });
  sizes.observe(canvas);
  const views = new IntersectionObserver(e => { seen = e[e.length - 1].isIntersecting; if (seen) wake(); });
  views.observe(canvas);
  document.fonts?.ready.then(wake);
  return { wake, play(ms) { begun = performance.now(); until = begun + ms; wake(); } };
}

const poly = (g, pts, fill) => { g.fillStyle = fill; g.beginPath(); pts.forEach(([x, y]) => g.lineTo(x, y)); g.closePath(); g.fill(); };
const disc = (g, x, y, r, fill) => { g.fillStyle = fill; g.beginPath(); g.arc(x, y, r, 0, 7); g.fill(); };
const rise = (g, y0, y1, a, b, ink = bone) => { const s = g.createLinearGradient(0, y0, 0, y1); s.addColorStop(0, ink(a)); s.addColorStop(1, ink(b)); return s; };
const across = (g, x0, x1, a, b, ink = bone) => { const s = g.createLinearGradient(x0, 0, x1, 0); s.addColorStop(0, ink(a)); s.addColorStop(1, ink(b)); return s; };

const STARS = (r => Array.from({ length: 140 }, () => [r(), r(), r(), r() * 7]))(rng(7));
function stars(g, w, h, clock, n = 140) {
  for (const [x, y, b, p] of STARS.slice(0, n)) {
    g.fillStyle = bone(.35 + b * .5 + .2 * Math.sin(clock / 900 + p));
    g.fillRect(x * w, y * h, PX, PX);
  }
}
const SWELL = (r => Array.from({ length: 900 }, () => [r(), r() ** 1.5, r(), r() * 7]))(rng(3));
// light(x, y) returns how brightly the water is lit there, 0 to 1
function water(g, w, y0, h, clock, light = () => 0, n = 900) {
  g.fillStyle = rise(g, y0, h, .34, .1, river); g.fillRect(0, y0, w, h - y0);
  for (const [x, d, b, p] of SWELL.slice(0, Math.min(900, n * w / 900))) {
    const y = y0 + d * (h - y0), len = (5 + 26 * b) * (.35 + d);
    const px = (x * w * 1.06 + Math.sin(clock / 1700 + p) * 9 * (.3 + d)) - 10;
    const glint = Math.sin(clock / 1100 + p * 3) * b;
    g.fillStyle = (glint > .72 ? bone : river)(clamp(.5 + .5 * glint + .85 * light(px, y)));
    g.fillRect(px, y, len, PX);
  }
}
function hills(g, w, y, top) {
  for (const [k, a, s] of [[1, .3, 1], [.68, .46, 5]]) {
    g.fillStyle = rise(g, y - top * k, y, a, .08, river); g.beginPath(); g.moveTo(0, y);
    for (let i = 0; i <= w + 8; i += 8) g.lineTo(i, y - top * k * (.52 + .32 * Math.sin(i / 210 + s) + .16 * Math.sin(i / 67 + s * 3)));
    g.lineTo(w, y); g.fill();
  }
}
// lit from the upper left. v, 0 to 1, varies the shape
function stone(g, x, y, r, ink = bone, a = 1, v = .5) {
  if (r < 2.6) { g.fillStyle = ink(a); g.fillRect(x - r, y - r, r * 2, r * 2); return; }
  const flat = .7 + v * .22, turn = v * 2.4 - 1.2;
  g.fillStyle = dark(1); g.beginPath(); g.ellipse(x, y, r + 1.6, r * flat + 1.6, turn, 0, 7); g.fill();
  if (r < 5) g.fillStyle = ink(a); else { const s = g.createRadialGradient(x - r * .4, y - r * .45, r * .1, x, y, r * 1.05); s.addColorStop(0, ink(a)); s.addColorStop(.5, ink(a * .82)); s.addColorStop(1, ink(a * .22)); g.fillStyle = s; }
  g.beginPath(); g.ellipse(x, y, r, r * flat, turn, 0, 7); g.fill();
}
// the mesh, seen from a little above. rim() goes on after the stones
function mesh(g, x, y, R, gap, tilt = 0) {
  const ry = R * .27; g.save(); g.translate(x, y); g.rotate(tilt); g.beginPath(); g.ellipse(0, 0, R, ry, 0, 0, 7); g.clip();
  g.fillStyle = dark(1); g.fillRect(-R, -ry, 2 * R, 2 * ry); g.fillStyle = bone(.62);
  for (let i = -R; i < R; i += gap) g.fillRect(i, -ry, PX, 2 * ry);
  for (let i = -ry; i < ry; i += Math.max(4, gap * .45)) g.fillRect(-R, i, 2 * R, PX);
  g.restore();
}
function rim(g, x, y, R, tilt = 0, handle = 50) {
  const ry = R * .27, k = clamp(R / 180, .45, 1); g.save(); g.translate(x, y); g.rotate(tilt); g.strokeStyle = bone(1);
  g.lineWidth = 12 * k; g.beginPath(); g.ellipse(0, 6 * k, R + 4, ry + 5, 0, 0, Math.PI); g.stroke();
  g.lineWidth = 5 * k; g.beginPath(); g.ellipse(0, 0, R + 4, ry + 4, 0, Math.PI, 0); g.stroke();
  g.fillStyle = bone(1); g.fillRect(-R - handle - 4, -4 * k, handle, 9 * k); g.fillRect(R + 4, -4 * k, handle, 9 * k); g.restore();
}
const LEVELS = ['error', 'warn', 'info', 'debug', 'trace'], SIZE = [14, 10, 7.5, 5, 2.4];
// the width of the holes for each level, between twice its SIZE and twice the next one's
const HOLE = [24, 17.5, 12.5, 7.4, 3.4], WIRE = 1.6, WALL = 50;
const GRAVEL = (r => Array.from({ length: 400 }, (_, i) => ({ k: [0, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 3, 3, 4, 4, 4, 4, 4, 4, 4][i % 20], x: r(), p: r(), v: r(), who: i % 5 === 3 })))(rng(31));
// A sieve cut open, with gravel falling on it. Nothing decides which stones
// stay: they bump into the wires, and the ones that fit the holes drop through.
// meshes is a list of { dy, hole, only }. only(stone) limits a mesh to some stones.
function sifter({ rate = 15, stay = 9, start = 0 } = {}) {
  let all = [], next = start, due = 0, last = 0, time = 0;
  function bump(d, x, y, r, vx) {
    const dx = d.x - x, dy = d.y - y, q = Math.hypot(dx, dy) || 1, over = d.r + r - q; if (over <= 0) return;
    const nx = dx / q, ny = dy / q; d.x += nx * over; d.y += ny * over;
    const v = (d.vx - vx) * nx + d.vy * ny; if (v < 0) { d.vx -= 1.25 * v * nx; d.vy -= 1.25 * v * ny; }
    d.vx += (vx - d.vx) * .02;
  }
  function step(dt, { x, y, R, top, sea, size, meshes }) {
    time += dt; const shake = 22 * Math.PI, sx = x + 2.5 * Math.sin(time * shake / 2), svx = 1.25 * shake * Math.cos(time * shake / 2);
    for (due += dt * rate; due > 1; due--) { const s = GRAVEL[next++ * 173 % 400]; all.push({ s, r: SIZE[s.k] * size, x: x + (s.x - .5) * R * 1.5, y: top - s.p * 30, vx: (s.v - .5) * 20, vy: 160, v: s.v, landed: 0, from: 0, wet: 0 }); }
    for (const d of all) {
      if (d.wet) { d.x += (34 + 30 * d.v) * dt; continue; }
      d.from = d.y;
      d.vy = Math.min(430, d.vy + 850 * dt); d.x += d.vx * dt; d.y += d.vy * dt;
      for (const m of meshes) {
        const my = y + m.dy; if (m.only && !m.only(d.s) || Math.abs(d.y - my) > d.r + WIRE) continue;
        const pitch = m.hole * size + 2 * WIRE, i = Math.round((d.x - sx) / pitch), n = Math.ceil((d.r + WIRE) / pitch);
        for (let j = i - n; j <= i + n; j++) if (Math.abs(j * pitch) <= R) bump(d, sx + j * pitch, my, WIRE, svx);
        if (!d.landed) d.landed = time;
      }
      if (meshes.length && d.y > y - WALL && d.y < y + 60) { const edge = R - d.r - 4; if (Math.abs(d.x - sx) > edge) { d.x = sx + Math.sign(d.x - sx) * edge; d.vx *= -.3; } }
      if (d.y > sea + 14 + d.v * 40) d.wet = time;
    }
    // stones also push each other. one that has waited long over a hole gets past the rest
    const on = all.filter(d => d.landed && !d.wet && d.y < y + 60).sort((a, b) => a.x - b.x);
    for (let i = 0; i < on.length; i++) for (let j = i + 1; j < on.length; j++) {
      const a = on[i], b = on[j], dx = b.x - a.x; if (dx > 28) break;
      const dy = b.y - a.y, sum = a.r + b.r, q2 = dx * dx + dy * dy; if (q2 >= sum * sum || !q2) continue;
      const small = a.r < b.r ? a : b; if (small.r < 11 * size && time - small.landed > 1.6 && meshes.every(m => m.only && !m.only(small.s) || small.r * 2 < m.hole * size)) continue;
      const q = Math.sqrt(q2), over = (sum - q) * .5, nx = dx / q, ny = dy / q, ma = a.r * a.r, mb = b.r * b.r, wa = mb / (ma + mb), wb = 1 - wa;
      a.x -= nx * over * 2 * wa; a.y -= ny * over * 2 * wa; b.x += nx * over * 2 * wb; b.y += ny * over * 2 * wb;
      const v = (b.vx - a.vx) * nx + (b.vy - a.vy) * ny; if (v < 0) { a.vx += v * nx * wa; a.vy += v * ny * wa; b.vx -= v * nx * wb; b.vy -= v * ny * wb; }
    }
    // the weight of a pile must not press a stone through a hole that is too small for it
    for (const d of on) for (const m of meshes) {
      const my = y + m.dy, half = m.hole * size / 2 + WIRE; if (m.only && !m.only(d.s) || d.r * 2 <= m.hole * size || d.from > my) continue;
      const seat = my - Math.sqrt((d.r + WIRE) ** 2 - half * half); if (d.y > seat) { d.y = seat; d.vy = Math.min(0, d.vy); }
    }
    // what stays is collected after a while, so that the sieve never fills up
    all = all.filter(d => d.wet ? time - d.wet < 3 : !(d.landed && time - d.landed > stay + d.v * 2));
  }
  return {
    run(clock, geo, seconds = 0) { const n = seconds ? seconds * 200 : Math.round(clamp((clock - last) / 1000, 0, .05) * 200); last = clock; for (let i = 0; i < n; i++) step(.005, geo); return time; },
    // stones, behind which the caller has drawn the water
    draw(g, ink) {
      for (const d of all) { const old = d.landed && !d.wet ? clamp((time - d.landed - stay - d.v * 2 + .6) / .6) : 0, a = d.wet ? .9 * (1 - (time - d.wet) / 3) : (d.s.k > 2 ? .9 : 1) * (1 - old); stone(g, d.x, d.y, d.r, ink(d.s), a, d.v); }
    },
    // the hoop behind the stones, then with front the cut edge and its wires
    frame(g, { x, y, R, size, meshes }, front) {
      const sx = still ? x : x + 2.5 * Math.sin(time * 11 * Math.PI), ry = R * .15;
      if (!front) {
        g.fillStyle = dark(1); g.beginPath(); g.ellipse(sx, y - WALL, R, ry, 0, Math.PI, 0); g.lineTo(sx + R, y); g.lineTo(sx - R, y); g.fill();
        g.strokeStyle = bone(1); g.lineWidth = 5; g.beginPath(); g.ellipse(sx, y - WALL, R, ry, 0, Math.PI, 0); g.stroke();
        g.strokeStyle = bone(.3); g.lineWidth = PX; g.beginPath(); g.ellipse(sx, y, R, ry, 0, Math.PI, 0); g.stroke();
        return;
      }
      const deep = Math.max(...meshes.map(m => m.dy));
      g.fillStyle = bone(1); for (const d of [-1, 1]) { g.fillRect(sx + d * R - 4, y - WALL - 2, 8, WALL + deep + 8); g.fillRect(sx + d * (R + 24) - 24, y - WALL + 10, 48, 7); }
      for (const m of meshes) { const pitch = m.hole * size + 2 * WIRE, n = Math.floor(R / pitch); g.fillStyle = (m.ink || bone)(1); for (let j = -n; j <= n; j++) g.fillRect(sx + j * pitch - 2, y + m.dy - 2, 4, 6); }
    } };
}
