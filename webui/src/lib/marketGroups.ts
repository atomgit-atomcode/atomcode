// 市场的筛选与分组：从组件里抽出来，才能对着「点了分类会怎样」写测试，
// 而不是靠截图人工看。

export interface CategoryLike {
  id: string;
  title?: string;
}

export interface PluginLike {
  name: string;
  title: string;
  summary: string;
  category: string;
  /** 额外分类：一个插件同时属于多个分区时用；缺省时只看 `category`。 */
  categories?: string[];
  tags: string[];
  version: string;
}

/** 插件所属的全部分类。`category` 永远在其中，`categories` 是额外出现在的分区。 */
export function categoriesOf(plugin: { category: string; categories?: string[] }): string[] {
  const extra = plugin.categories ?? [];
  if (extra.length === 0) return [plugin.category];
  return Array.from(new Set([plugin.category, ...extra]));
}

export interface InstalledLike {
  name: string;
  version: string;
}

/** 按分类与搜索词筛。`category === 'all'` 表示不筛分类。 */
export function filterPlugins<T extends PluginLike>(
  plugins: T[],
  category: string,
  query: string,
): T[] {
  const needle = query.trim().toLowerCase();
  return plugins.filter((plugin) => {
    if (category !== 'all' && !categoriesOf(plugin).includes(category)) return false;
    if (!needle) return true;
    return (
      plugin.name.toLowerCase().includes(needle) ||
      plugin.title.toLowerCase().includes(needle) ||
      plugin.summary.toLowerCase().includes(needle) ||
      plugin.tags.some((tag) => tag.toLowerCase().includes(needle))
    );
  });
}

/** 按分类分组，顺序跟仓库定义的分类一致；未声明的分类排在末尾、按 id 排。 */
export function groupByCategory<T extends PluginLike>(
  plugins: T[],
  categories: CategoryLike[],
): Array<{ id: string; title: string; plugins: T[] }> {
  const buckets = new Map<string, T[]>();
  for (const plugin of plugins) {
    // 一个插件可以属于多个分类：每个分区都得到它，侧栏计数与分组才不会对不上。
    for (const id of categoriesOf(plugin)) {
      const list = buckets.get(id) ?? [];
      list.push(plugin);
      buckets.set(id, list);
    }
  }
  const order = new Map(categories.map((entry, index) => [entry.id, index]));
  const titles = new Map(categories.map((entry) => [entry.id, entry.title ?? entry.id]));
  return [...buckets.entries()]
    .map(([id, items]) => ({
      id,
      title: titles.get(id) ?? id,
      plugins: items.slice().sort((left, right) => left.name.localeCompare(right.name)),
    }))
    .sort((left, right) => {
      const lo = order.get(left.id);
      const ro = order.get(right.id);
      if (lo !== undefined && ro !== undefined) return lo - ro;
      if (lo !== undefined) return -1;
      if (ro !== undefined) return 1;
      return left.id.localeCompare(right.id);
    });
}

/** 已装包的版本，或 null。 */
export function installedVersionOf(installed: InstalledLike[], name: string): string | null {
  return installed.find((record) => record.name === name)?.version ?? null;
}
