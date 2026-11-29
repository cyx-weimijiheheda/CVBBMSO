((origin, loginPath, action) => {
  if (window.location.origin !== origin) return;

  if (action === 'reload') {
    window.location.reload();
  } else if (action === 'back') {
    const { pathname, hash } = window.location;
    const hashRoute = hash.startsWith('#/') && hash !== '#/' && hash !== '#/index';
    const home = (pathname === '/' || pathname === '/index') && !hashRoute;
    if (home || pathname === loginPath) return;

    const navigation = window.navigation;
    const index = navigation?.currentEntry?.index;
    const previous = index > 0 ? navigation.entries()[index - 1] : undefined;
    if (previous?.url) {
      const target = new URL(previous.url);
      if (target.origin === origin && target.protocol === window.location.protocol
          && !target.username && !target.password && target.pathname !== loginPath) {
        navigation.traverseTo(previous.key);
        return;
      }
    }
    window.location.replace(`${origin}/index`);
  }
})
