(async ({ source, current_key, target, key }) => {
  const navigation = window.navigation;
  const current = navigation?.currentEntry;
  if (window.location.href !== source || (current?.key ?? null) !== current_key) {
    return 'failed';
  }

  try {
    if (!navigation) {
      window.location.replace(target);
      return 'pending';
    }
    let result;
    if (key === null) {
      result = navigation.navigate(target, { history: 'replace' });
    } else {
      const previous = navigation.entries()[current.index - 1];
      if (previous?.key !== key || previous.url !== target) return 'failed';
      result = navigation.traverseTo(key);
    }
    // A route handler can fail after commit, when the browser has already moved.
    void result.finished.catch(() => {});
    await result.committed;
    return 'committed';
  } catch {
    return 'failed';
  }
})
