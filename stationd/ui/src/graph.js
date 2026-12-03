// Orthogonal edges drawn over measured cards (ported from the ours dashboard graph).
// A line is {bus, kind, src, tgt, pts: [[x, y], ...]}; hops to the same target share a bus.

const NS = "http://www.w3.org/2000/svg";
export const EDGE_KINDS = ["input", "sel", "cand", "warn", "bad"];

function segmentsOf(lines) {
  const segs = [];
  for (const L of lines) for (let i = 0; i < L.pts.length - 1; i++) segs.push({ bus: L.bus, a: L.pts[i], b: L.pts[i + 1] });
  return segs;
}

// Horizontal segments that pass over another bus's vertical segment get a line jump.
function crossings(segs) {
  const out = [];
  for (const h of segs) {
    if (h.a[1] !== h.b[1]) continue;
    const y = h.a[1], x1 = Math.min(h.a[0], h.b[0]), x2 = Math.max(h.a[0], h.b[0]);
    for (const v of segs) {
      if (v.bus === h.bus || v.a[0] !== v.b[0]) continue;
      const x = v.a[0], y1 = Math.min(v.a[1], v.b[1]), y2 = Math.max(v.a[1], v.b[1]);
      if (x > x1 + 8 && x < x2 - 8 && y > y1 + 1 && y < y2 - 1) out.push({ h, x });
    }
  }
  return out;
}

/**
 * Routes hops {bus, kind, src, tgt, sx, sy, tx, ty} through the vertical corridor [xL, xR]:
 * one lane per bus, lanes ordered by local swaps to cross least. Sets `pts` on each hop and
 * returns the junction dots where several sources join a bus.
 */
export function corridor(hops, xL, xR) {
  const buses = new Map();
  for (const h of hops) {
    if (!buses.has(h.bus)) buses.set(h.bus, { bus: h.bus, ty: h.ty, hops: [] });
    buses.get(h.bus).hops.push(h);
  }
  const B = [...buses.values()];
  if (!B.length) return [];
  const build = (order) => {
    const lanes = new Map(order.map((b, i) => [b.bus, order.length === 1 ? (xL + xR) / 2 : xL + (i * (xR - xL)) / (order.length - 1)]));
    return hops.map((h) => {
      const lx = lanes.get(h.bus);
      h.lane = lx;
      h.pts = Math.abs(h.sy - h.ty) < 1 ? [[h.sx, h.sy], [h.tx, h.ty]] : [[h.sx, h.sy], [lx, h.sy], [lx, h.ty], [h.tx, h.ty]];
      return { bus: h.bus, pts: h.pts };
    });
  };
  const cost = (order) => crossings(segmentsOf(build(order))).length;
  let best = null;
  for (const start of [[...B].sort((a, b) => a.ty - b.ty), [...B].sort((a, b) => b.ty - a.ty)]) {
    let order = start, c = cost(order), improved = true;
    while (improved) {
      improved = false;
      for (let i = 0; i < order.length - 1; i++) {
        const next = [...order];
        [next[i], next[i + 1]] = [next[i + 1], next[i]];
        const nc = cost(next);
        if (nc < c) {
          order = next;
          c = nc;
          improved = true;
        }
      }
    }
    if (!best || c < best.c) best = { order, c };
  }
  build(best.order);
  const dots = [];
  for (const b of B) {
    const bent = b.hops.filter((h) => Math.abs(h.sy - h.ty) >= 1);
    const ys = [...new Set(bent.map((h) => h.sy))];
    if (ys.length < 2) continue;
    const far = ys.reduce((a, y) => (Math.abs(y - b.ty) > Math.abs(a - b.ty) ? y : a));
    for (const y of ys) {
      if (y === far) continue;
      const h = bent.find((x) => x.sy === y);
      dots.push({ x: h.lane, y, kind: h.kind, src: h.src, tgt: h.tgt });
    }
  }
  return dots;
}

function pathD(P, hops) {
  const R = 8, J = 5;
  let d = `M${P[0][0]} ${P[0][1]}`;
  for (let i = 0; i < P.length - 1; i++) {
    const a = P[i], b = P[i + 1], last = i === P.length - 2;
    const dx = Math.sign(b[0] - a[0]), dy = Math.sign(b[1] - a[1]);
    const len = Math.abs(b[0] - a[0]) + Math.abs(b[1] - a[1]);
    const r = last ? 0 : Math.min(R, len / 2, (Math.abs(P[i + 2][0] - b[0]) + Math.abs(P[i + 2][1] - b[1])) / 2);
    if (dy === 0) {
      const xs = [...new Set(hops.filter((h) => h.h.a === a && h.h.b === b).map((h) => h.x))].sort((p, q) => dx * (p - q));
      for (const x of xs) d += `L${x - dx * J} ${a[1]}A${J} ${J} 0 0 ${dx > 0 ? 1 : 0} ${x + dx * J} ${a[1]}`;
    }
    d += `L${b[0] - dx * r} ${b[1] - dy * r}`;
    if (!last) {
      const c = P[i + 2];
      d += `Q${b[0]} ${b[1]} ${b[0] + Math.sign(c[0] - b[0]) * r} ${b[1] + Math.sign(c[1] - b[1]) * r}`;
    }
  }
  return d;
}

/** An SVG overlay with the lines (arrowheads, line jumps) and junction dots. */
export function edgesSvg(width, height, lines, dots) {
  const svg = document.createElementNS(NS, "svg");
  svg.classList.add("gedges");
  svg.setAttribute("aria-hidden", "true");
  svg.setAttribute("width", width);
  svg.setAttribute("height", height);
  const defs = document.createElementNS(NS, "defs");
  for (const k of EDGE_KINDS) {
    const m = document.createElementNS(NS, "marker");
    const attrs = { id: `gm-${k}`, viewBox: "0 0 10 10", refX: "9", refY: "5", markerWidth: "9", markerHeight: "9", orient: "auto", markerUnits: "userSpaceOnUse" };
    for (const [a, v] of Object.entries(attrs)) m.setAttribute(a, v);
    const p = document.createElementNS(NS, "path");
    p.setAttribute("d", "M0 0L10 5L0 10z");
    p.classList.add("gtip", `k-${k}`);
    m.append(p);
    defs.append(m);
  }
  svg.append(defs);
  const hops = crossings(segmentsOf(lines));
  // Fallbacks first, so the route in use is drawn on top.
  const order = [...lines].sort((a, b) => (a.kind === "sel") - (b.kind === "sel"));
  for (const L of order) {
    if (L.pts.length < 2) continue;
    const p = document.createElementNS(NS, "path");
    p.setAttribute("d", pathD(L.pts, hops));
    p.setAttribute("class", `edge-line k-${L.kind}`);
    p.setAttribute("marker-end", `url(#gm-${L.kind})`);
    p.dataset.from = L.src;
    p.dataset.to = L.tgt;
    svg.append(p);
  }
  for (const d of dots) {
    const c = document.createElementNS(NS, "circle");
    c.setAttribute("cx", d.x);
    c.setAttribute("cy", d.y);
    c.setAttribute("r", 3.4);
    c.setAttribute("class", `gjoin k-${d.kind}`);
    c.dataset.from = d.src;
    c.dataset.to = d.tgt;
    svg.append(c);
  }
  return svg;
}

/** Dims everything but `id`, the edges touching it and the nodes at their other ends. */
export function focus(world, id) {
  unfocus(world);
  if (!id) return;
  const mark = (id) => world.querySelector(`[data-node="${CSS.escape(id)}"]`)?.classList.add("hl");
  for (const p of world.querySelectorAll("svg.gedges [data-from]")) {
    if (p.dataset.from !== id && p.dataset.to !== id) continue;
    p.classList.add("hl");
    mark(p.dataset.from);
    mark(p.dataset.to);
  }
  mark(id);
  world.classList.add("focus");
}

export function unfocus(world) {
  world.classList.remove("focus");
  for (const e of world.querySelectorAll(".hl")) e.classList.remove("hl");
}
