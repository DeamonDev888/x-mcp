// APIs that X's scripts read and Obscura does not have. Without this one, X's app stops before it
// asks its server for anything, and every page stays empty.
for (const name of ['PerformanceResourceTiming', 'PerformanceNavigationTiming']) {
  if (typeof globalThis[name] === 'undefined') {
    const Parent = name === 'PerformanceNavigationTiming'
      ? globalThis.PerformanceResourceTiming
      : globalThis.PerformanceEntry;
    const shim = { [name]: class extends (Parent ?? Object) {} }[name];
    Object.defineProperty(globalThis, name, { value: shim, writable: true, configurable: true });
  }
}

// Obscura's Element.prototype.animate is a stub that does not update getComputedStyle().
// Compute interpolated color and transform (rotate) for active Web Animations so standard
// animation-based style reads return real browser values.
if (typeof Element !== 'undefined' && typeof getComputedStyle === 'function') {
  const activeAnims = new WeakMap();
  const origAnimate = Element.prototype.animate;
  const origGCS = globalThis.getComputedStyle;

  const EASINGS = {
    linear: [0, 0, 1, 1],
    ease: [0.25, 0.1, 0.25, 1],
    'ease-in': [0.42, 0, 1, 1],
    'ease-out': [0, 0, 0.58, 1],
    'ease-in-out': [0.42, 0, 0.58, 1],
  };

  const parseEasing = (raw) => {
    if (!raw || typeof raw !== 'string') return EASINGS.linear;
    const s = raw.trim().toLowerCase();
    if (EASINGS[s]) return EASINGS[s];
    const m = s.match(/^cubic-bezier\(\s*([^,]+),\s*([^,]+),\s*([^,]+),\s*([^)]+)\)$/);
    if (!m) return EASINGS.linear;
    const nums = m.slice(1).map(Number);
    return nums.every(Number.isFinite) ? nums : EASINGS.linear;
  };

  const evalBezier = (pts, t) => {
    if (t <= 0) return 0;
    if (t >= 1) return 1;
    const [x1, y1, x2, y2] = pts;
    if (x1 === y1 && x2 === y2) return t;
    const sample = (a, b, u) => ((1 - 3 * b + 3 * a) * u + (3 * b - 6 * a)) * u * u + 3 * a * u;
    let lo = 0, hi = 1;
    for (let i = 0; i < 40; i++) {
      const mid = (lo + hi) * 0.5;
      if (sample(x1, x2, mid) < t) lo = mid; else hi = mid;
    }
    return sample(y1, y2, (lo + hi) * 0.5);
  };

  const parseColor = (raw) => {
    if (typeof raw !== 'string') return null;
    const s = raw.trim().toLowerCase();
    let m = s.match(/^#([0-9a-f]{3}|[0-9a-f]{6})$/);
    if (m) {
      const h = m[1].length === 3 ? m[1].replace(/./g, '$&$&') : m[1];
      return [parseInt(h.slice(0, 2), 16), parseInt(h.slice(2, 4), 16), parseInt(h.slice(4, 6), 16), 1];
    }
    m = s.match(/^rgba?\(\s*([\d.]+)[,\s]+([\d.]+)[,\s]+([\d.]+)(?:[,\s/]+([\d.]+))?\s*\)$/);
    if (m) return [Number(m[1]), Number(m[2]), Number(m[3]), m[4] !== undefined ? Number(m[4]) : 1];
    return null;
  };

  const mixColor = (a, b, t) => {
    const clamp = (v) => Math.max(0, Math.min(255, Math.round(v)));
    const r = clamp(a[0] + (b[0] - a[0]) * t);
    const g = clamp(a[1] + (b[1] - a[1]) * t);
    const bl = clamp(a[2] + (b[2] - a[2]) * t);
    const al = Math.max(0, Math.min(1, a[3] + (b[3] - a[3]) * t));
    return al < 1 ? `rgba(${r}, ${g}, ${bl}, ${Number(al.toFixed(4))})` : `rgb(${r}, ${g}, ${bl})`;
  };

  const parseRotate = (raw) => {
    if (typeof raw !== 'string') return null;
    const s = raw.trim().toLowerCase();
    if (s === 'none') return 0;
    const m = s.match(/^rotate\(\s*([-+]?[\d.]+)(deg|rad|turn)?\s*\)$/);
    if (!m) return null;
    const v = Number(m[1]);
    if (!Number.isFinite(v)) return null;
    if (m[2] === 'rad') return (v * 180) / Math.PI;
    if (m[2] === 'turn') return v * 360;
    return v;
  };

  const formatRotate = (deg) => {
    const rad = (deg * Math.PI) / 180;
    const c = Math.cos(rad);
    const s = Math.sin(rad);
    const f = (n) => (Math.abs(n) < 1e-6 ? 0 : Number(n.toFixed(6)));
    return `matrix(${f(c)}, ${f(s)}, ${f(-s)}, ${f(c)}, 0, 0)`;
  };

  const normalizeKeyframes = (kf) => {
    if (!kf) return [];
    if (Array.isArray(kf)) return kf.map((item) => ({ ...item }));
    if (typeof kf === 'object') {
      let len = 0;
      for (const k of Object.keys(kf)) {
        if (Array.isArray(kf[k])) len = Math.max(len, kf[k].length);
      }
      if (len === 0) return [{ ...kf }];
      const out = [];
      for (let i = 0; i < len; i++) {
        const frame = {};
        for (const k of Object.keys(kf)) {
          const val = kf[k];
          frame[k] = Array.isArray(val) ? val[Math.min(i, val.length - 1)] : val;
        }
        out.push(frame);
      }
      return out;
    }
    return [];
  };

  const computeEntry = (entry) => {
    const { frames, duration, delay, easing, fill } = entry;
    if (frames.length < 2) return null;
    const localTime = entry.paused
      ? entry.currentTime
      : entry.currentTime + (performance.now() - entry.anchor);
    const activeTime = localTime - delay;
    let progress;
    if (activeTime < 0) {
      if (fill !== 'backwards' && fill !== 'both') return null;
      progress = 0;
    } else if (duration > 0 && activeTime > duration) {
      if (fill !== 'forwards' && fill !== 'both') return null;
      progress = 1;
    } else if (duration <= 0) {
      progress = activeTime >= 0 ? 1 : 0;
    } else {
      progress = activeTime / duration;
    }
    const n = frames.length - 1;
    const offsets = frames.map((f, i) => (typeof f.offset === 'number' ? f.offset : i / n));
    let idx = 0;
    while (idx < n - 1 && progress > offsets[idx + 1]) idx++;
    const span = offsets[idx + 1] - offsets[idx];
    const segT = span > 0 ? Math.max(0, Math.min(1, (progress - offsets[idx]) / span)) : 1;
    const eased = evalBezier(parseEasing(frames[idx].easing || easing), segT);
    const f0 = frames[idx];
    const f1 = frames[idx + 1];
    const out = {};
    if (f0.color !== undefined && f1.color !== undefined) {
      const c0 = parseColor(f0.color);
      const c1 = parseColor(f1.color);
      if (c0 && c1) out.color = mixColor(c0, c1, eased);
    }
    if (f0.transform !== undefined && f1.transform !== undefined) {
      const r0 = parseRotate(f0.transform);
      const r1 = parseRotate(f1.transform);
      if (r0 !== null && r1 !== null) out.transform = formatRotate(r0 + (r1 - r0) * eased);
    }
    return out;
  };

  Element.prototype.animate = function (keyframes, options) {
    const nativeAnim = origAnimate ? origAnimate.call(this, keyframes, options) : {};
    const opts = typeof options === 'number' ? { duration: options } : (options || {});
    const entry = {
      frames: normalizeKeyframes(keyframes),
      duration: Number(opts.duration) || 0,
      delay: Number(opts.delay) || 0,
      easing: opts.easing || 'linear',
      fill: opts.fill || 'none',
      currentTime: 0,
      anchor: performance.now(),
      paused: false,
    };
    let set = activeAnims.get(this);
    if (!set) {
      set = new Set();
      activeAnims.set(this, set);
    }
    set.add(entry);
    const el = this;
    return new Proxy(nativeAnim, {
      get(target, prop) {
        if (prop === 'currentTime') {
          return entry.paused
            ? entry.currentTime
            : entry.currentTime + (performance.now() - entry.anchor);
        }
        if (prop === 'pause') {
          return () => {
            if (!entry.paused) {
              entry.currentTime += performance.now() - entry.anchor;
              entry.paused = true;
            }
            if (typeof target.pause === 'function') target.pause();
          };
        }
        if (prop === 'play') {
          return () => {
            if (entry.paused) {
              entry.anchor = performance.now();
              entry.paused = false;
            }
            if (typeof target.play === 'function') target.play();
          };
        }
        if (prop === 'cancel') {
          return () => {
            const list = activeAnims.get(el);
            if (list) list.delete(entry);
            if (typeof target.cancel === 'function') target.cancel();
          };
        }
        if (prop === 'finish') {
          return () => {
            entry.currentTime = entry.duration + entry.delay;
            entry.paused = true;
            if (typeof target.finish === 'function') target.finish();
          };
        }
        const val = target[prop];
        return typeof val === 'function' ? val.bind(target) : val;
      },
      set(target, prop, value) {
        if (prop === 'currentTime') {
          entry.currentTime = Number(value) || 0;
          entry.anchor = performance.now();
          try { target.currentTime = value; } catch {}
          return true;
        }
        target[prop] = value;
        return true;
      },
    });
  };

  globalThis.getComputedStyle = function (el, pseudo) {
    const style = origGCS.call(this, el, pseudo);
    if (pseudo || !el) return style;
    const set = activeAnims.get(el);
    if (!set || set.size === 0) return style;
    const overrides = {};
    for (const entry of set) {
      const vals = computeEntry(entry);
      if (vals) Object.assign(overrides, vals);
    }
    if (overrides.color === undefined && overrides.transform === undefined) return style;
    return new Proxy(style, {
      get(target, prop) {
        if (prop === 'color' && overrides.color !== undefined) return overrides.color;
        if (prop === 'transform' && overrides.transform !== undefined) return overrides.transform;
        if (prop === 'getPropertyValue') {
          return (name) => {
            if (name === 'color' && overrides.color !== undefined) return overrides.color;
            if (name === 'transform' && overrides.transform !== undefined) return overrides.transform;
            return target.getPropertyValue(name);
          };
        }
        const val = target[prop];
        return typeof val === 'function' ? val.bind(target) : val;
      },
    });
  };
}

// Obscura does not print rejected promises that nothing handles: report them, for diagnosis.
// console.error is taken before the page's scripts run, so that their wrappers do not see this.
{
  const report = console.error.bind(console);
  addEventListener('unhandledrejection', (event) => {
    try {
      const reason = event.reason;
      const text = reason instanceof Error ? `${reason.name}: ${reason.message}`
        : typeof reason === 'string' ? reason : typeof reason;
      report(`Unhandled rejection: ${text}`);
    } catch {}
  });
}
