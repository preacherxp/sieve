package sieve.probe;

import java.io.File;
import java.nio.file.Path;

/**
 * Called by instrumented code. Loaded by the bootstrap class loader, so that JDK file APIs and
 * project classes in any class loader reach the same state. It never touches files itself.
 */
public final class Probe {
    /** Everything not attributed to a test class or a context startup. */
    public static final Bucket UNATTRIBUTED = new Bucket();

    private static volatile Bucket current = UNATTRIBUTED;

    /** The methods {@link #current} has, or {@link #ASK_THREAD} while each thread has its own. */
    private static volatile boolean[] seen = UNATTRIBUTED.seen();

    private static final boolean[] ASK_THREAD = new boolean[0];

    public static Bucket current() {
        return current;
    }

    /** Both change under one lock: methods seen by one bucket must not count for another. */
    public static void switchTo(Bucket bucket) {
        synchronized (Probe.class) {
            current = bucket;
            seen = bucket == PER_THREAD ? ASK_THREAD : bucket.seen();
        }
    }

    /** The bucket needed a larger array. */
    static void grown(Bucket bucket) {
        synchronized (Probe.class) {
            if (current == bucket && bucket != PER_THREAD) {
                seen = bucket.seen();
            }
        }
    }

    /** As {@link #current}: test classes overlap, and each thread has its own bucket. */
    public static final Bucket PER_THREAD = new Bucket();

    /** The bucket of the test class whose test this thread runs. */
    private static final ThreadLocal<Bucket> OWNER = new ThreadLocal<>();

    private static final class Slot {
        final Thread thread;
        final Bucket owner;
        /** The methods the owner has; only the thread itself uses it. */
        boolean[] seen;

        Slot(Thread thread, Bucket owner) {
            this.thread = thread;
            this.owner = owner;
            seen = owner.seen();
        }
    }

    /**
     * Copies of {@link #OWNER}, faster to read. Only a thread writes its own, and only while it
     * has an owner: a table that kept other threads would keep their class loaders too.
     */
    private static final Slot[] SLOTS = new Slot[1024];

    public static Bucket owner() {
        Thread thread = Thread.currentThread();
        int at = ThreadKey.of(thread) & SLOTS.length - 1;
        Slot slot = SLOTS[at];
        if (slot != null && slot.thread == thread) {
            return slot.owner;
        }
        Bucket owner = OWNER.get();
        if (owner != null) {
            SLOTS[at] = new Slot(thread, owner);
        }
        return owner;
    }

    public static void own(Bucket bucket) {
        OWNER.set(bucket);
        Thread thread = Thread.currentThread();
        int at = ThreadKey.of(thread) & SLOTS.length - 1;
        Slot slot = SLOTS[at];
        if (bucket != null) {
            SLOTS[at] = new Slot(thread, bucket);
        } else if (slot != null && slot.thread == thread) {
            SLOTS[at] = null;
        }
    }

    /** Fork/join tasks report themselves, so that a waiting thread's help is not its own work. */
    public static volatile boolean tasks;

    /** Per thread, the owners that the fork/join tasks in progress set aside. */
    private static final ThreadLocal<java.util.ArrayDeque<Object>> ASIDE =
            ThreadLocal.withInitial(java.util.ArrayDeque::new);

    /** A thread runs any queued task while it waits for one: whose work it is, is unknown. */
    public static void taskStarted() {
        Bucket owner = owner();
        ASIDE.get().push(owner == null ? NOTHING : owner);
        if (owner != null) {
            own(null);
        }
    }

    public static void taskFinished() {
        Object owner = ASIDE.get().poll();
        Bucket previous = owner instanceof Bucket bucket ? bucket : null;
        if (owner() != previous) {
            own(previous);
        }
    }

    /** Counts singleton creations, whose work moves to their context's bucket. */
    public static volatile int singletons;

    /** Work of threads without an owner, which counts for all overlapping classes. */
    public static volatile Bucket unowned = UNATTRIBUTED;

    private static Bucket bucket() {
        Bucket bucket = current;
        if (bucket != PER_THREAD) {
            return bucket;
        }
        bucket = owner();
        return bucket != null ? bucket : unowned;
    }

    /** Absolute workspace path ending in a separator; file reads elsewhere are ignored. */
    public static volatile String root;

    /** The workspace's real path, when a symlink or another spelling leads to it. */
    public static volatile String realRoot;

    /** Set when a read may have gone unrecorded; the run then keeps no records. */
    public static volatile boolean failed;

    /** What went wrong first, for the message. */
    public static volatile String problem = "";

    private static void failed(Throwable error) {
        if (!failed) {
            StackTraceElement[] trace = error.getStackTrace();
            problem = error + (trace.length > 0 ? " at " + trace[0] : "");
        }
        failed = true;
    }

    /** Each Spring context owns the initialization of the singletons its factory creates. */
    private static final java.util.Map<Object, Bucket> SINGLETONS = new java.util.WeakHashMap<>();

    private Probe() {}

    public static void roots(Path workspace) {
        String absolute = workspace.toAbsolutePath().toString();
        String real = absolute;
        try {
            real = workspace.toRealPath().toString();
        } catch (java.io.IOException ignored) {
            // The absolute path is all there is.
        }
        realRoot = real.endsWith(File.separator) ? real : real + File.separator;
        root = absolute.endsWith(File.separator) ? absolute : absolute + File.separator;
    }

    /** Set by the agent; the methods below pass on what test frameworks do. */
    public static volatile Hooks hooks;

    private static void hook(java.util.function.Consumer<Hooks> call) {
        Hooks hooks = Probe.hooks;
        try {
            if (hooks != null) {
                call.accept(hooks);
            }
        } catch (Throwable error) {
            failed(error);
        }
    }

    @SuppressWarnings("unchecked")
    public static java.util.Set<?> select(java.util.Set<?> classes) {
        Object[] kept = {classes};
        hook(hooks -> kept[0] = hooks.select((java.util.Set<Object>) classes));
        return (java.util.Set<?>) kept[0];
    }

    @SuppressWarnings("unchecked")
    public static java.util.Iterator<?> remaining(java.util.Iterator<?> classes) {
        Object[] kept = {classes};
        hook(hooks -> kept[0] = hooks.remaining((java.util.Iterator<Object>) classes));
        return (java.util.Iterator<?>) kept[0];
    }

    public static boolean drop(Object definition) {
        boolean[] drop = {false};
        hook(hooks -> drop[0] = hooks.drop(definition));
        return drop[0];
    }

    public static void started(Object runner) {
        hook(hooks -> hooks.started(runner));
    }

    public static void finished(Object runner) {
        hook(hooks -> hooks.finished(runner));
    }

    public static void nodeStarted(Object task, Object descriptor) {
        hook(hooks -> hooks.nodeStarted(task, descriptor));
    }

    public static void nodeFinished(Object task) {
        hook(hooks -> hooks.nodeFinished(task));
    }

    public static void failure(Object failure) {
        hook(hooks -> hooks.failed(failure));
    }

    public static void testng(Object testng) {
        hook(hooks -> hooks.testng(testng));
    }

    public static void flush() {
        hook(Hooks::flush);
    }

    /** In every project method, and short, so that the JIT still inlines the smallest ones. */
    public static void hit(int id) {
        boolean[] seen = Probe.seen;
        if (seen == ASK_THREAD) {
            Thread thread = Thread.currentThread();
            Slot slot = SLOTS[ThreadKey.of(thread) & SLOTS.length - 1];
            if (slot == null || slot.thread != thread) {
                first(id);
                return;
            }
            seen = slot.seen;
        }
        if (id >= seen.length || !seen[id]) {
            first(id);
        }
    }

    private static void first(int id) {
        Bucket bucket = bucket();
        bucket.hit(id);
        Thread thread = Thread.currentThread();
        Slot slot = SLOTS[ThreadKey.of(thread) & SLOTS.length - 1];
        if (slot != null && slot.thread == thread && slot.owner == bucket) {
            slot.seen = bucket.seen();
        }
    }

    // Library use is class-wide, including the Gradle worker's own background traffic.
    public static void library(int id) {
        bucket().markHit(id);
    }

    public static void context(Object factory, Bucket bucket) {
        synchronized (SINGLETONS) {
            SINGLETONS.put(factory, bucket);
        }
    }

    /** Per thread, the bucket each singleton creation in progress set, innermost first. */
    private static final ThreadLocal<java.util.ArrayDeque<Object>> SET =
            ThreadLocal.withInitial(java.util.ArrayDeque::new);

    private static final Object NOTHING = new Object();

    public static Bucket singletonStarting(Object factory) {
        Bucket previous = current;
        Object set = NOTHING;
        try {
            synchronized (SINGLETONS) {
                Bucket bucket = SINGLETONS.get(factory);
                if (bucket != null) {
                    singletons++;
                    switchTo(bucket);
                    set = bucket;
                }
            }
        } catch (Throwable error) {
            failed(error);
        } finally {
            SET.get().push(set);
        }
        return previous;
    }

    /**
     * Restores the bucket only while the creation's own bucket is still current: a singleton
     * created on a background thread may finish after the next test class started.
     */
    public static void singletonFinished(Bucket previous) {
        try {
            Object set = SET.get().poll();
            if (set != null && set != NOTHING && current == set) {
                switchTo(previous);
            }
        } catch (Throwable error) {
            failed(error);
        }
    }

    /** A Spring interceptor or argument resolver can return or reject a call before its body. */
    public static void invocation(java.lang.reflect.Method method, Object target) {
        try {
            // Spring Data can implement a repository method on the proxy alone.
            if (method.getDeclaringClass().isInterface() && method.getDeclaringClass().isInstance(target)) {
                java.lang.reflect.Method resolved = target.getClass().getMethod(method.getName(), method.getParameterTypes());
                if (!java.lang.reflect.Proxy.isProxyClass(resolved.getDeclaringClass())) {
                    method = resolved;
                }
            }
            String descriptor = java.lang.invoke.MethodType.methodType(method.getReturnType(), method.getParameterTypes()).descriptorString();
            bucket().invocation(method.getDeclaringClass().getName().replace('.', '/') + "#" + method.getName() + descriptor);
        } catch (Throwable error) {
            failed(error);
        }
    }

    public static void file(Object target) {
        record(target, "");
    }

    /** A directory listing, whose entries count rather than the directory's existence. */
    public static void list(Object target) {
        record(target, LISTED);
    }

    /** Marks listed directories in the recorded paths. */
    public static final String LISTED = "ls:";

    /** Marks a jar, in method names and recorded paths. */
    public static final String JAR = "jar:";

    /** Counts for every test class: a jar whose use cannot be attributed. */
    public static void always(int id) {
        UNATTRIBUTED.hit(id);
    }

    /** Entries of a jar were read, as class bytes or resources. */
    public static void jar(Object target) {
        if (root == null || !(target instanceof java.util.zip.ZipFile zip)) {
            return;
        }
        try {
            String path = zip.getName();
            if (path.endsWith(".jar")) {
                bucket().file(JAR + path);
            }
        } catch (Throwable error) {
            failed(error);
        }
    }

    private static void record(Object target, String kind) {
        String root = Probe.root;
        if (root == null || target == null) {
            return;
        }
        try {
            String path;
            if (target instanceof File file) {
                path = file.getAbsolutePath();
            } else if (target instanceof Path p) {
                if (!"file".equals(p.getFileSystem().provider().getScheme())) {
                    return;
                }
                path = p.toAbsolutePath().toString();
            } else if (target instanceof String name) {
                path = new File(name).getAbsolutePath();
            } else {
                return;
            }
            if (path == null) {
                return; // A mock: the JDK cannot open it either.
            }
            String real = realRoot;
            boolean inside = path.startsWith(root) || real != null && path.startsWith(real);
            if (inside && !path.endsWith(".class")) {
                bucket().file(kind + path);
            }
        } catch (Throwable error) {
            // A probe must never change the behavior of the code it observes.
            failed(error);
        }
    }
}
