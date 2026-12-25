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
