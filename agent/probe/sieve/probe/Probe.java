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

    public static volatile Bucket current = UNATTRIBUTED;

    /** Absolute workspace path ending in a separator; file reads elsewhere are ignored. */
    public static volatile String root;

    /** The workspace's real path, when a symlink or another spelling leads to it. */
    public static volatile String realRoot;

    /** Set when a read may have gone unrecorded; the run then keeps no records. */
    public static volatile boolean failed;

    /** What went wrong in a test framework hook, for the message. */
    public static volatile String problem = "";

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
            problem = String.valueOf(error);
            failed = true;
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

    public static void failure(Object failure) {
        hook(hooks -> hooks.failed(failure));
    }

    public static void testng(Object testng) {
        hook(hooks -> hooks.testng(testng));
    }

    public static void flush() {
        hook(Hooks::flush);
    }

    public static void hit(int id) {
        current.hit(id);
    }

    // Library use is class-wide, including the Gradle worker's own background traffic.
    public static void library(int id) {
        current.markHit(id);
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
                    current = bucket;
                    set = bucket;
                }
            }
        } catch (Throwable error) {
            failed = true;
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
                current = previous;
            }
        } catch (Throwable error) {
            failed = true;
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
            current.invocation(method.getDeclaringClass().getName().replace('.', '/') + "#" + method.getName() + descriptor);
        } catch (Throwable error) {
            failed = true;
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
                current.file(JAR + path);
            }
        } catch (Throwable error) {
            failed = true;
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
            String real = realRoot;
            boolean inside = path.startsWith(root) || real != null && path.startsWith(real);
            if (inside && !path.endsWith(".class")) {
                current.file(kind + path);
            }
        } catch (Throwable error) {
            // A probe must never change the behavior of the code it observes.
            failed = true;
        }
    }
}
