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
