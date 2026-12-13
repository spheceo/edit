/** Runs `work` over `items` at most `limit` at a time; each result (or what it threw), in order. */
export async function limited<T, R>(items: T[], limit: number, work: (item: T) => Promise<R>): Promise<PromiseSettledResult<R>[]> {
  const out: PromiseSettledResult<R>[] = new Array(items.length);
  let next = 0;
  const lane = async () => {
    while (next < items.length) {
      const at = next++;
      try {
        out[at] = { status: "fulfilled", value: await work(items[at]!) };
      } catch (reason) {
        out[at] = { status: "rejected", reason };
      }
    }
  };
  await Promise.all(Array.from({ length: Math.min(limit, items.length) }, lane));
  return out;
}
