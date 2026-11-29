((origin, loginPath) => {
  if (window.location.origin !== origin) return;

  const { pathname, hash, protocol } = window.location;
  const hashRoute = hash.startsWith('#/') && hash !== '#/' && hash !== '#/index';
  const home = (pathname === '/' || pathname === '/index') && !hashRoute;
  if (home || pathname === loginPath) return;

  const navigation = window.navigation;
  const homeUrl = `${origin}/index`;
  if (!navigation) {
    window.location.replace(homeUrl);
    return;
  }

  const index = navigation.currentEntry?.index;
  const previous = index > 0 ? navigation.entries()[index - 1] : undefined;
  let request;
  if (previous?.url) {
    const target = new URL(previous.url);
    if (target.origin === origin && target.protocol === protocol
        && !target.username && !target.password && target.pathname !== loginPath) {
      request = navigation.traverseTo(previous.key);
    }
  }
  request ??= navigation.navigate(homeUrl, { history: 'replace' });

  // Site cancellation can reject both promises after the request is dispatched.
  void request.committed.catch(() => {});
  void request.finished.catch(() => {});
})
