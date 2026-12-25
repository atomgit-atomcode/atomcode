interface SearchableSkill { name: string; display_name?: string | null; description?: string | null }

/** Every word must appear somewhere in the skill; name matches come first. */
export function matchSkills<T extends SearchableSkill>(skills: readonly T[], query: string): T[] {
  const words = query.trim().toLowerCase().replace(/^\//, '').split(/\s+/).filter(Boolean);
  if (!words.length) return [...skills];
  const title = (skill: T) => `${skill.name} ${skill.display_name ?? ''}`.toLowerCase();
  const named = (skill: T) => words.every(word => title(skill).includes(word));
  const found = skills.filter(skill => {
    const text = `${title(skill)} ${skill.description ?? ''}`.toLowerCase();
    return words.every(word => text.includes(word));
  });
  return [...found.filter(named), ...found.filter(skill => !named(skill))];
}

/** Skills under the plugin they come from (`plugin:skill`), those of no plugin
 *  first. Within a group the order given is kept. */
export function groupSkills<T extends { name: string }>(skills: readonly T[]): { plugin: string; skills: { skill: T; short: string }[] }[] {
  const groups = new Map<string, { skill: T; short: string }[]>();
  for (const skill of skills) {
    const cut = skill.name.indexOf(':');
    const plugin = cut > 0 ? skill.name.slice(0, cut) : '';
    const group = groups.get(plugin) ?? [];
    group.push({ skill, short: cut > 0 ? skill.name.slice(cut + 1) : skill.name });
    groups.set(plugin, group);
  }
  return [...groups].map(([plugin, list]) => ({ plugin, skills: list })).sort((a, b) => Number(a.plugin !== '') - Number(b.plugin !== ''));
}
