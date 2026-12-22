package sieve.probe;

/**
 * Where a thread's slot is. The identity hash code can take hundreds of nanoseconds for a
 * thread, so on Java 19+ the agent replaces it by {@code Thread.threadId()} as this class loads.
 * Java 17 has only {@code getId()}, which a project's thread class could override.
 */
final class ThreadKey {
    private ThreadKey() {}

    static int of(Thread thread) {
        return System.identityHashCode(thread);
    }
}
