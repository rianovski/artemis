// Names in one list often share a project prefix ("demo-shopv2-be-cms",
// "demo-shopv2-fe-web"). In a narrow column that prefix is all that shows, so
// lists drop it and say it once.

/**
 * The prefix, up to and including a "-", "." or "_", that most of the names
 * start with: the longest one shared by the largest group of names with the
 * same first word, when that group holds at least two different names and
 * half of them. Names outside it are shown whole. "" when there is none.
 */
export function sharedPrefix(names: readonly string[]): string {
  const distinct = [...new Set(names.filter(Boolean))];
  const groups = new Map<string, string[]>();
  for (const name of distinct) {
    const m = /^[^-._]+[-._]/.exec(name);
    if (m) groups.set(m[0], [...(groups.get(m[0]) ?? []), name]);
  }
  const group = [...groups.values()].sort((a, b) => b.length - a.length)[0] ?? [];
  if (group.length < 2 || group.length * 2 < distinct.length) return "";
  let prefix = group[0];
  for (const name of group) {
    let i = 0;
    while (i < prefix.length && i < name.length && prefix[i] === name[i]) i++;
    prefix = prefix.slice(0, i);
  }
  const cut = Math.max(prefix.lastIndexOf("-"), prefix.lastIndexOf("."), prefix.lastIndexOf("_"));
  prefix = prefix.slice(0, cut + 1);
  return prefix && group.every((n) => n.length > prefix.length) ? prefix : "";
}
