package sieve.probe;

import java.util.Arrays;
import java.util.Set;
import java.util.concurrent.ConcurrentHashMap;

/** The methods and files one test class, one context startup, or the unattributed rest used. */
public final class Bucket {
    private final Thread owner;
    private volatile boolean crossedThreads;

    public Bucket() { this(null); }
    public Bucket(Thread owner) { this.owner = owner; }
    public boolean crossedThreads() { return crossedThreads; }

    private volatile boolean[] methods = new boolean[4096];
    private final Set<String> files = ConcurrentHashMap.newKeySet();
    private final Set<String> invocations = ConcurrentHashMap.newKeySet();

    private static final boolean[] NONE = new boolean[0];

    /** The methods that need no further call, or none when every call checks its thread. */
    boolean[] seen() {
        return owner == null ? methods : NONE;
    }

    private void checkThread() {
        if (owner != null && owner != Thread.currentThread()) {
            crossedThreads = true;
        }
    }

    void hit(int id) {
        checkThread();
        markHit(id);
    }

    void markHit(int id) {
        boolean[] seen = methods;
        if (id < seen.length && seen[id]) {
            return;
        }
        mark(id);
    }

    private void mark(int id) {
        boolean grown;
        synchronized (this) {
            boolean[] seen = methods;
            grown = id >= seen.length;
            if (grown) {
                seen = Arrays.copyOf(seen, Math.max(id + 1, seen.length * 2));
            }
            seen[id] = true;
            methods = seen;
        }
        if (grown) {
            Probe.grown(this);
        }
    }

    void file(String path) {
        files.add(path);
    }

    void invocation(String method) {
        checkThread();
        invocations.add(method);
    }

    public Set<String> invocations() {
        return invocations;
    }

    public synchronized boolean[] methods() {
        return methods.clone();
    }

    public Set<String> files() {
        return files;
    }
}
