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
