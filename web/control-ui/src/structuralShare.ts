//! 轮询结果的结构共享：内容未变的条目沿用上一份对象引用，整体未变时沿用上一份容器。
//! 输入是上一份与本次读取的列表或 Map，输出是可直接交给 setState 的结果；让 memo 组件与 useMemo
//! 在数据没变时跳过重算。只比较可 JSON 序列化的展示数据，不负责请求、合并语义或排序。

/** 每个对象只序列化一次；上一份结果在下一轮比较时直接取缓存。 */
const encoded = new WeakMap<object, string>();
function encode(value: unknown): string {
  if (typeof value !== "object" || value === null) return JSON.stringify(value);
  let text = encoded.get(value);
  if (text === undefined) {
    text = JSON.stringify(value);
    encoded.set(value, text);
  }
  return text;
}

const same = (a: unknown, b: unknown) => a === b || encode(a) === encode(b);

/** 按 key 复用内容相同的旧条目；顺序与条目都没变时返回旧数组。 */
export function shareList<T>(prev: T[], next: T[], key: (item: T) => string): T[] {
  const old = new Map(prev.map((item) => [key(item), item]));
  let changed = prev.length !== next.length;
  const out = next.map((item, index) => {
    const before = old.get(key(item));
    const kept = before !== undefined && same(before, item) ? before : item;
    if (kept !== prev[index]) changed = true;
    return kept;
  });
  return changed ? out : prev;
}

/** 复用内容相同的旧值；键集合与值都没变时返回旧 Map。 */
export function shareMap<K, V>(prev: Map<K, V>, next: Map<K, V>): Map<K, V> {
  let changed = prev.size !== next.size;
  const out = new Map<K, V>();
  for (const [key, value] of next) {
    const before = prev.get(key);
    const kept = prev.has(key) && same(before, value) ? before as V : value;
    if (kept !== before) changed = true;
    out.set(key, kept);
  }
  return changed ? out : prev;
}
