((origin, loginPath) => {
  if (window.location.origin !== origin) return { kind: 'unchanged' };

  const { pathname, hash, href } = window.location;
  const hashRoute = hash.startsWith('#/') && hash !== '#/' && hash !== '#/index';
  const home = (pathname === '/' || pathname === '/index') && !hashRoute;
  if (home || pathname === loginPath) return { kind: 'unchanged' };

  const navigation = window.navigation;
  const current = navigation?.currentEntry;
  const previous = current?.index > 0 ? navigation.entries()[current.index - 1] : undefined;
  if (previous?.url) {
    const target = new URL(previous.url);
    if (target.origin === origin && target.protocol === window.location.protocol
        && !target.username && !target.password && target.pathname !== loginPath) {
      return {
        kind: 'navigate', source: href, current_key: current.key,
        target: previous.url, key: previous.key,
      };
    }
  }
  return {
    kind: 'navigate', source: href, current_key: current?.key ?? null,
    target: `${origin}/index`, key: null,
  };
})
