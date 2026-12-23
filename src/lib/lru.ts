/** A small least-recently-used cache for rendered text, bounded by entry
 *  count AND by the total size of what it holds: a streaming answer asks for
 *  a new, longer text on every tick, and those one-off entries must age out
 *  while the settled blocks around them stay. */
export class LruCache {
	private map = new Map<string, string>();
	private chars = 0;
	private maxEntries: number;
	private maxChars: number;

	constructor(maxEntries: number, maxChars: number) {
		this.maxEntries = maxEntries;
		this.maxChars = maxChars;
	}

	get size(): number {
		return this.map.size;
	}

	get(key: string): string | undefined {
		const value = this.map.get(key);
		if (value === undefined) return undefined;
		// Re-insert: a Map iterates in insertion order, so the front is the
		// entry unused for longest.
		this.map.delete(key);
		this.map.set(key, value);
		return value;
	}

	set(key: string, value: string): void {
		const cost = key.length + value.length;
		const old = this.map.get(key);
		if (old !== undefined) {
			this.chars -= key.length + old.length;
			this.map.delete(key);
		}
		// One entry larger than the whole budget is not worth keeping.
		if (cost > this.maxChars) return;
		this.map.set(key, value);
		this.chars += cost;
		while (this.map.size > this.maxEntries || this.chars > this.maxChars) {
			const first = this.map.entries().next().value;
			if (first === undefined) break;
			this.map.delete(first[0]);
			this.chars -= first[0].length + first[1].length;
		}
	}
}
