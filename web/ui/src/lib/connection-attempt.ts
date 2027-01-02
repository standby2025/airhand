import type { Problem } from "./api";

// Connection replies and stream events are independent deliveries. A terminal
// event invalidates its whole attempt, including a success reply still in flight.
export class ConnectionAttempt {
  private generation = 0;
  private pending: number | null = null;
  private notified = false;
  private established = false;

  get automatic(): boolean { return this.established; }
  manual() { this.established = false; }
  granted() { this.established = true; }
  closed() {
    // A stream can close before the connect reply. That still proves the
    // handshake succeeded: do not allow a tokenless retry after revocation.
    this.granted();
    this.invalidate();
  }

  begin(): number {
    this.notified = false;
    this.pending = ++this.generation;
    return this.generation;
  }
  accepts(generation: number): boolean { return generation === this.generation; }
  finish(generation: number) {
    if (this.pending === generation) this.pending = null;
  }
  invalidate() {
    this.generation++;
    this.pending = null;
  }
  get attempting(): boolean { return this.pending !== null; }

  /** HostOnline or a new relay connection can overtake the offline reply.
   * Remember it for this attempt only, even with a coarse browser clock. */
  notifyOnline() { this.notified = true; }

  plan(reason: Problem, failures: number, pairing: boolean, recovery = reason.recovery) {
    // Only local socket loss can lack a Rust decision. Never replay a pairing code.
    if (!recovery && reason.kind === "consoleLost" && !pairing) {
      return { state: "reconnecting", delay: 5_000, failures } as const;
    }
    switch (recovery?.action) {
      case "whenOnline":
        return { state: "waiting", notified: this.notified, failures: 0 } as const;
      case "after":
        return { state: "reconnecting", delay: recovery.delayMs, failures: recovery.failures } as const;
      default:
        return null;
    }
  }
}
