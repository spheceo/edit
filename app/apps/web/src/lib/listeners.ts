/** A stable subscription for React and direct listeners. Each source owns its subscribers. */
export class Listeners {
  private readonly callbacks = new Set<() => void>();

  readonly subscribe = (listener: () => void) => {
    this.callbacks.add(listener);
    return () => {
      this.callbacks.delete(listener);
    };
  };

  emit() {
    for (const listener of this.callbacks) listener();
  }
}
