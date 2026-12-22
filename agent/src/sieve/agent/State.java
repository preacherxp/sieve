package sieve.agent;

import java.io.File;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.Collections;
import java.util.IdentityHashMap;
import java.util.LinkedHashMap;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Map;
import java.util.Properties;
import java.util.Set;
import java.util.TreeSet;
import java.util.concurrent.ConcurrentHashMap;
import sieve.probe.Bucket;
import sieve.probe.Probe;

/**
 * What this test JVM ran, per top-level test class, and the conversation with the {@code sieve}
 * binary: it decides which classes to drop and turns the raw evidence into test records.
 */
final class State {
    private static Path workspace;
    private static String sieve;
    private static String mode = "off";
    private static String base;
    private static String session = "";
    private static Properties options = new Properties();
    private static String inputs;
    /**
     * When the agent started, before any test class was loaded. The process start time is not
     * used: Linux reports it with second resolution, after classes compiled moments earlier.
     */
    private static final long STARTED = System.currentTimeMillis();

    private static final Map<String, Integer> IDS = new ConcurrentHashMap<>();
    private static final List<String> METHODS = Collections.synchronizedList(new ArrayList<>());
    private static final List<String> ERRORS = Collections.synchronizedList(new ArrayList<>());

    private static final class Run {
        final Bucket own;
        final Map<String, Bucket> cases = new LinkedHashMap<>();
        boolean ambiguous;
        final Set<Bucket> contexts = Collections.newSetFromMap(new IdentityHashMap<>());
        Cohort cohort;
        boolean failed;
        /** A test's assumption did not hold, which counts as a failure unless others passed. */
        boolean aborted;
        boolean succeeded;
        boolean spring;

        Run(String name) {
            own = own(name);
        }
    }

    /**
     * Test classes that overlap, directly or through others. What a thread does while it runs
     * a test counts for that test's class; work on any other thread counts for all of them.
     */
    private static final class Cohort {
        final Set<String> members = new LinkedHashSet<>();
        final Set<Bucket> buckets = Collections.newSetFromMap(new IdentityHashMap<>());
        final int singletons = Probe.singletons;
        /** Work without an owner, once classes overlap. */
        Bucket unowned;
        /**
         * The members share everything, as threads do not tell whose work it is: a Spring
         * context serves several classes, or a thread runs one class's tests during another's.
         */
        boolean mixed;

        boolean shared() {
            return unowned != null;
        }
    }

    /** The classes running now, or null between classes. */
    private static Cohort cohort;
    /** Per class, the bucket of its own work, which may start before the class is reported. */
    private static final Map<String, Bucket> OWN = new LinkedHashMap<>();
    /** Per class whose tests ran within others, the buckets of those. */
    private static final Map<String, Set<Bucket>> HOSTS = new LinkedHashMap<>();
    /** Per class, how many nodes of its test tree are in progress. */
    private static final Map<String, Integer> OPEN = new LinkedHashMap<>();

    /** A node in progress on a thread, with the bucket that thread had before. */
    private record Frame(Object task, String name, Bucket previous) {}

    private static final ThreadLocal<java.util.ArrayDeque<Frame>> FRAMES = ThreadLocal.withInitial(java.util.ArrayDeque::new);

    private static synchronized Bucket own(String name) {
        return OWN.computeIfAbsent(name, key -> new Bucket());
    }

    /** Adds a class to those running now. */
    private static Cohort join(String name) {
        if (cohort == null) {
            cohort = new Cohort();
        }
        if (cohort.members.add(name)) {
            Bucket own = own(name);
            cohort.buckets.add(own);
            OWNERS.put(own, cohort);
        }
        if (!cohort.shared() && cohort.members.size() > 1) {
            parallel = true;
            cohort.unowned = new Bucket();
            cohort.buckets.add(cohort.unowned);
            cohort.mixed |= !STARTING.isEmpty() || !Probe.tasks;
            for (String member : cohort.members) {
                Run run = RUNS.get(member);
                cohort.mixed |= run != null && run.spring;
            }
            Probe.unowned = cohort.unowned;
            if (STARTING.isEmpty()) {
                Probe.switchTo(Probe.PER_THREAD);
            }
        }
        return cohort;
    }

    /** After the last running class, later work stays with it until the next one starts. */
    private static void leave(String name) {
        if (OPEN.isEmpty() && ACTIVE.isEmpty() && cohort != null) {
            cohort.mixed |= cohort.singletons != Probe.singletons;
            cohort = null;
            if (Probe.current() == Probe.PER_THREAD) {
                Probe.switchTo(own(name));
            }
        }
    }

    /**
     * This thread starts a node of a class's tests, before any of the class's code runs.
     * {@code name} is null for a node of no class; {@code within} are the classes that the
     * named one contains here, whose tests count for both.
     */
    static synchronized void nodeStarted(Object task, String name, List<String> within) {
        Bucket previous = Probe.owner();
        FRAMES.get().push(new Frame(task, name, previous));
        if (name == null) {
            return;
        }
        boolean first = OPEN.merge(name, 1, Integer::sum) == 1 && !ACTIVE.containsKey(name);
        join(name);
        Bucket own = own(name);
        for (String inner : within) {
            HOSTS.computeIfAbsent(inner, key -> Collections.newSetFromMap(new IdentityHashMap<>())).add(own);
        }
        // A thread that waits for one class may run another's tests, or a test launches tests.
        cohort.mixed |= previous != null && previous != own;
        if (first && !cohort.shared() && STARTING.isEmpty()) {
            Probe.switchTo(own);
        }
        Probe.own(own);
    }

    static synchronized void nodeFinished(Object task) {
        java.util.ArrayDeque<Frame> frames = FRAMES.get();
        if (frames.stream().noneMatch(frame -> frame.task == task)) {
            return;
        }
        // Frames above it ended with an exception.
        Frame frame;
        do {
            frame = frames.pop();
            Probe.own(frame.previous);
            if (frame.name != null && OPEN.merge(frame.name, -1, Integer::sum) == 0) {
                OPEN.remove(frame.name);
                leave(frame.name);
            }
        } while (frame.task != task);
    }

    private static final Map<String, Run> RUNS = new LinkedHashMap<>();
    /** Weak, so that contexts the cache evicts can be collected; contexts use identity equality. */
    private static final Map<Object, Bucket> CONTEXTS = new java.util.WeakHashMap<>();
    private static final java.util.concurrent.atomic.AtomicInteger INSTRUMENTED = new java.util.concurrent.atomic.AtomicInteger();
    private static final Set<String> DROPPED = new TreeSet<>();
    private static final Set<String> DROPPED_METHODS = new TreeSet<>();
    private static final Set<String> FLUSHED = new LinkedHashSet<>();
    private static final Map<String, Integer> ACTIVE = new LinkedHashMap<>();
    private static final Map<Bucket, Cohort> OWNERS = new IdentityHashMap<>();
    private static boolean parallel;
    private static String selectionNote = "";
    private static Set<String> skip;
    private static List<String> classpath;
    /** Jars of the class path that the build packaged inside the workspace. */
    private static List<String> packaged = List.of();

    private State() {}

    static synchronized void configure(Path workspace, String sieve, Properties options) {
        State.workspace = workspace;
        State.sieve = sieve;
        State.mode = options.getProperty("mode", "select");
        State.base = options.getProperty("base");
        State.session = options.getProperty("session", "");
        State.options = options;
    }

    /**
     * The options, system properties, and JVM arguments that {@code sieve} turns into the
     * context digest. Frozen at discovery: Surefire applies its test properties after premain.
     */
    private static String inputs() {
        if (inputs != null) {
            return inputs;
        }
        StringBuilder out = new StringBuilder("{\"options\":");
        object(out, options);
        out.append(",\"properties\":");
        object(out, System.getProperties());
        out.append(",\"arguments\":");
        try {
            strings(out, java.lang.management.ManagementFactory.getRuntimeMXBean().getInputArguments());
        } catch (Throwable error) {
            out.append("null");
        }
        inputs = out.append("}\n").toString();
        return inputs;
    }

    /**
     * The jars of the test class path outside the workspace. Jars without classes may still be
     * read as resources by anyone: they count for every test class.
     */
    static synchronized List<String> classpath() {
        if (classpath != null) {
            return classpath;
        }
        // Surefire's manifest-only booter jar stands in for the class path in `java.class.path`
        // on some versions, and its test class path property on others; the union covers both.
        String value = System.getProperty("java.class.path", "") + File.pathSeparator
                + System.getProperty("surefire.test.class.path", "") + File.pathSeparator
                + System.getProperty("jdk.module.path", "");
        Path root = workspace.toAbsolutePath().normalize();
        Path real = root;
        try {
            real = workspace.toRealPath();
        } catch (IOException ignored) {
            // The absolute path stands for it.
        }
        Set<String> jars = new TreeSet<>();
        Set<String> inside = new TreeSet<>();
        for (String entry : value.split(File.pathSeparator)) {
            if (entry.isEmpty() || !entry.endsWith(".jar")) {
                continue;
            }
            Path path = Path.of(entry).toAbsolutePath().normalize();
            try {
                path = path.toRealPath();
            } catch (IOException ignored) {
                // Keep the normalized path.
            }
            if (Files.isRegularFile(path)) {
                (path.startsWith(root) || path.startsWith(real) ? inside : jars).add(path.toString());
            }
        }
        classpath = List.copyOf(jars);
        packaged = List.copyOf(inside);
        // Reading the jars here goes through the probed zip methods; park them in a bucket
        // nobody reads.
        Bucket previous = Probe.current();
        Probe.switchTo(new Bucket());
        try {
            for (String jar : classpath) {
                if (!hasClasses(jar)) {
                    Probe.always(method(Probe.JAR + jar));
                }
            }
        } finally {
            Probe.switchTo(previous);
        }
        return classpath;
    }

    private static boolean hasClasses(String jar) {
        try (java.util.jar.JarFile file = new java.util.jar.JarFile(jar, false)) {
            return file.stream().anyMatch(entry -> entry.getName().endsWith(".class"));
        } catch (IOException | RuntimeException error) {
            return false;
        }
    }

    static boolean enabled() {
        return workspace != null && !mode.equals("off");
    }

    /** Whether this run keeps records; without them it only selects, and nothing is probed. */
    static boolean evidence() {
        return !"false".equals(options.getProperty("evidence"));
    }

    static boolean testMethods() {
        return "true".equals(options.getProperty("test_methods"));
    }

    static int method(String name) {
        return IDS.computeIfAbsent(name, key -> {
            synchronized (METHODS) {
                METHODS.add(key);
                return METHODS.size() - 1;
            }
        });
    }

    static void error(String message) {
        ERRORS.add(message);
    }

    static void instrumented() {
        INSTRUMENTED.incrementAndGet();
    }

    /** {@code a.B$C} and {@code a.B} both belong to the record of {@code a.B}. */
    static String top(String className) {
        int nested = className.indexOf('$');
        return nested < 0 ? className : className.substring(0, nested);
    }

    private static String jdk() {
        return System.getProperty("java.vm.vendor", "") + " " + System.getProperty("java.vm.version", "");
    }

    private static boolean explicit() {
        for (String property : new String[] {"test", "it.test"}) {
            String value = System.getProperty(property);
            if (value != null && !value.isBlank()) {
                return true;
            }
        }
        return false;
    }

    private static Path scratch(String prefix) throws IOException {
        Path dir = workspace.resolve(".sieve").resolve(session.isEmpty() ? "env-run" : "run");
        Files.createDirectories(dir);
        return Files.createTempFile(dir, prefix + "-" + ProcessHandle.current().pid() + "-", ".tmp");
    }

    /**
     * Runs {@code sieve} with the context inputs on its standard input, and output going to a
     * log: a forked test JVM's standard streams may carry the build tool's own protocol.
     */
    private static boolean call(List<String> arguments) {
        try {
            List<String> command = new ArrayList<>();
            command.add(sieve);
            command.addAll(arguments);
            File log = workspace.resolve(".sieve").resolve("agent.log").toFile();
            Process process = new ProcessBuilder(command)
                    .redirectErrorStream(true)
                    .redirectOutput(ProcessBuilder.Redirect.appendTo(log))
                    .start();
            try (java.io.OutputStream in = process.getOutputStream()) {
                in.write(inputs().getBytes(StandardCharsets.UTF_8));
            } catch (IOException error) {
                // It exited without reading them, and its status tells why.
            }
            int status = process.waitFor();
            if (status != 0) {
                System.err.println("sieve: " + arguments.get(0) + " failed with status " + status + "; see " + log);
            }
            return status == 0;
        } catch (IOException | InterruptedException error) {
            System.err.println("sieve: cannot run " + sieve + ": " + error);
            return false;
        }
    }

    /** Top-level test classes that may be dropped, decided once per JVM. */
    static synchronized Set<String> skip() {
        if (skip != null) {
            return skip;
        }
        skip = Set.of();
        inputs();
        if (!enabled() || !mode.equals("select") || explicit()) {
            selectionNote = explicit() ? "Explicit native test filter; record selection disabled"
                    : "Full test execution requested; record selection disabled";
            return skip;
        }
        try {
            Path out = scratch("decide");
            Path jars = scratch("classpath");
            Files.write(jars, classpath(), StandardCharsets.UTF_8);
            List<String> arguments = new ArrayList<>(List.of("decide", "--workspace", workspace.toString(), "--jdk", jdk(), "--out", out.toString(), "--session", session, "--classpath", jars.toString()));
            if (base != null && !base.isEmpty()) {
                arguments.addAll(List.of("--base", base));
            }
            boolean decided = call(arguments);
            Files.deleteIfExists(jars);
            if (decided) {
                Set<String> names = new TreeSet<>();
                for (String line : Files.readAllLines(out, StandardCharsets.UTF_8)) {
                    if (!line.isBlank()) {
                        names.add(line);
                    }
                }
                skip = names;
            } else {
                selectionNote = "Record selection failed; see .sieve/agent.log";
            }
            Files.deleteIfExists(out);
        } catch (IOException error) {
            selectionNote = "Record selection unavailable: " + error;
            System.err.println("sieve: selection unavailable, running every test: " + error);
        }
        return skip;
    }

    static synchronized void dropped(String name) {
        DROPPED.add(name);
    }

    static synchronized void droppedMethod(String key) {
        DROPPED_METHODS.add(key);
    }

    static synchronized void classOnly(String name) {
        RUNS.get(name).ambiguous = true;
    }

    static synchronized void methodStarted(String name, String method) {
        Run run = RUNS.get(name);
        if (run == null || !ACTIVE.containsKey(name)) {
            return;
        }
        if (run.ambiguous || run.cohort.shared() || run.spring || Probe.current() != run.own
                || run.cases.containsKey(method)) {
            run.ambiguous = true;
            return;
        }
        Bucket bucket = new Bucket(Thread.currentThread());
        run.cases.put(method, bucket);
        run.cohort.buckets.add(bucket);
        Probe.switchTo(bucket);
    }

    static synchronized void methodFinished(String name, String method) {
        Run run = RUNS.get(name);
        if (run != null && Probe.current() == run.cases.get(method)) {
            Probe.switchTo(run.own);
        } else if (run != null) {
            run.ambiguous = true;
        }
    }

    static synchronized void classStarted(String name) {
        inputs();
        if (ACTIVE.containsKey(name)) {
            RUNS.get(name).ambiguous = true;
            ACTIVE.put(name, ACTIVE.get(name) + 1);
            return;
        }
        Run run = RUNS.computeIfAbsent(name, Run::new);
        // One class can execute again under another engine or launcher plan in the same JVM.
        run.ambiguous |= run.cohort != null;
        if (run.cohort != null && run.cohort.shared()) {
            run.contexts.addAll(run.cohort.mixed ? run.cohort.buckets : Set.of(run.cohort.unowned));
        }
        FLUSHED.remove(name);
        run.cohort = join(name);
        run.cohort.buckets.addAll(run.contexts);
        ACTIVE.put(name, 1);
        if (!cohort.shared()) {
            Probe.switchTo(STARTING.isEmpty() ? run.own : STARTING.peek());
        }
    }

    static synchronized void classFinished(String name) {
        int depth = ACTIVE.getOrDefault(name, 0);
        if (depth > 1) {
            ACTIVE.put(name, depth - 1);
            return;
        }
        if (ACTIVE.remove(name) != null && ACTIVE.isEmpty()) {
            // A startup that never finished, such as one on an old Boot without `ready`, ends
            // with the class that started it.
            for (Bucket bucket : STARTING) {
                if (!CLAIMABLE.contains(bucket)) {
                    RUNS.get(name).contexts.add(bucket);
                }
            }
            STARTING.clear();
            // Work that outlives a class, such as messages its tests sent and did not await,
            // stays with it: tests are assumed not to depend on what earlier ones left behind.
            Probe.switchTo(cohort.shared() ? Probe.PER_THREAD : RUNS.get(name).own);
            leave(name);
        }
    }

    static synchronized void succeeded(String name) {
        RUNS.computeIfAbsent(name, Run::new).succeeded = true;
    }

    static synchronized void aborted(String name) {
        Run run = RUNS.computeIfAbsent(name, Run::new);
        run.aborted = true;
        run.ambiguous = true;
    }

    static synchronized void failed(String name) {
        if (name == null) {
            for (Run run : RUNS.values()) {
                run.failed = true;
            }
        } else {
            RUNS.computeIfAbsent(name, Run::new).failed = true;
        }
    }

    /** A failure without the platform's test tree: any class running now may have caused it. */
    static synchronized void failedRunning(String name) {
        if (name != null || ACTIVE.isEmpty()) {
            failed(name);
        }
        for (String running : ACTIVE.keySet()) {
            RUNS.get(running).failed = true;
        }
    }

    /** Startups in progress: a Spring Boot run brackets the context it creates. */
    private static final java.util.ArrayDeque<Bucket> STARTING = new java.util.ArrayDeque<>();
    /** Buckets of Boot runs, which end when Boot reports the run ready or failed. */
    private static final Set<Bucket> BOOT = Collections.newSetFromMap(new IdentityHashMap<>());
    /** Buckets that belong to a test context, which test classes claim when they use it. */
    private static final Set<Bucket> CLAIMABLE = Collections.newSetFromMap(new IdentityHashMap<>());

    private static Bucket resumed() {
        if (!STARTING.isEmpty()) {
            return STARTING.peek();
        }
        if (cohort != null && cohort.shared()) {
            return Probe.PER_THREAD;
        }
        Run run = ACTIVE.isEmpty() ? null : RUNS.get(ACTIVE.keySet().iterator().next());
        return run == null ? Probe.UNATTRIBUTED : run.own;
    }

    private static Bucket startupBucket() {
        Bucket bucket = new Bucket();
        if (cohort != null) {
            cohort.mixed = true;
            cohort.buckets.add(bucket);
            OWNERS.put(bucket, cohort);
        }
        return bucket;
    }

    static synchronized void bootStarting() {
        Bucket bucket = startupBucket();
        BOOT.add(bucket);
        STARTING.push(bucket);
        Probe.switchTo(bucket);
    }

    /**
     * A Boot run that no test context claimed, such as one a test starts itself, counts for the
     * running test class.
     */
    static synchronized void bootFinished() {
        Bucket bucket = STARTING.poll();
        if (bucket != null && !CLAIMABLE.contains(bucket)) {
            adopt(bucket);
        }
        Probe.switchTo(resumed());
    }

    private static void adopt(Bucket bucket) {
        if (!ACTIVE.isEmpty()) {
            for (String name : ACTIVE.keySet()) {
                Run run = RUNS.get(name);
                run.contexts.add(bucket);
                run.cohort.buckets.add(bucket);
            }
        } else {
            UNCLAIMED.add(bucket);
        }
    }

    /** Startup work outside any test class, which then counts for every test class. */
    private static final List<Bucket> UNCLAIMED = new ArrayList<>();

    /** Work done while a context starts counts for every test class that uses the context. */
    static synchronized void contextStarting(Object context) {
        Bucket bucket = STARTING.peek();
        if (bucket == null || !BOOT.contains(bucket) || CLAIMABLE.contains(bucket)) {
            bucket = startupBucket();
            STARTING.push(bucket);
        }
        CLAIMABLE.add(bucket);
        CONTEXTS.put(context, bucket);
        try {
            Object factory = context.getClass().getMethod("getBeanFactory").invoke(context);
            Probe.context(factory, bucket);
        } catch (ReflectiveOperationException | RuntimeException error) {
            error("context bean factory: " + error);
        }
        Probe.switchTo(bucket);
    }

    static synchronized void contextStarted(Object context) {
        Bucket bucket = CONTEXTS.get(context);
        if (bucket != null && !BOOT.contains(bucket) && STARTING.peek() == bucket) {
            STARTING.pop();
            Probe.switchTo(resumed());
        }
    }

    static synchronized void usesContext(String testClass, Object context) {
        Run run = RUNS.computeIfAbsent(top(testClass), Run::new);
        run.spring = true;
        Bucket bucket = CONTEXTS.get(context);
        if (bucket != null) {
            run.contexts.add(bucket);
            if (run.cohort != null) {
                run.cohort.buckets.add(bucket);
            }
        }
        if (run.cohort != null) {
            run.cohort.mixed = true;
        }
    }

    /** Writes the classes finished since the last flush and has {@code sieve} record them. */
    static synchronized void flush() {
        // Concurrent test plans may finish independently; their overlap evidence is not final yet.
        if (!enabled() || !ACTIVE.isEmpty() || !OPEN.isEmpty()) {
            return;
        }
        try {
            Path raw = scratch("raw");
            Files.writeString(raw, json(), StandardCharsets.UTF_8);
            call(List.of("record", "--workspace", workspace.toString(), "--raw", raw.toString()));
            Files.deleteIfExists(raw);
        } catch (IOException error) {
            System.err.println("sieve: cannot write test records: " + error);
        }
        FLUSHED.addAll(RUNS.keySet());
    }

    private static String json() {
        // Resource-only jars register their ids before the names are copied.
        List<String> jars = classpath();
        String[] names;
        synchronized (METHODS) {
            names = METHODS.toArray(String[]::new);
        }
        List<String> errors = new ArrayList<>(ERRORS);
        if (Probe.failed) {
            errors.add(("a probe failed while observing test execution " + Probe.problem).trim());
        }
        if (evidence() && INSTRUMENTED.get() == 0 && !RUNS.isEmpty()) {
            // Tests ran, yet no project class was probed: the output directories did not match.
            errors.add("no project class was instrumented");
        }
        StringBuilder out = new StringBuilder("{\"jdk\":");
        string(out, jdk());
        out.append(",\"session\":");
        string(out, session);
        out.append(",\"started\":").append(STARTED);
        out.append(",\"evidence\":").append(evidence());
        out.append(",\"parallel\":").append(parallel);
        out.append(",\"parallel_safe\":true");
        out.append(",\"selection_note\":");
        string(out, selectionNote);
        out.append(",\"errors\":");
        strings(out, errors);
        out.append(",\"dropped\":");
        strings(out, new ArrayList<>(DROPPED));
        out.append(",\"classpath\":");
        strings(out, jars);
        out.append(",\"packaged\":");
        strings(out, packaged);
        out.append(",\"tests\":[");
        boolean first = true;
        for (Map.Entry<String, Run> entry : RUNS.entrySet()) {
            if (FLUSHED.contains(entry.getKey()) || ACTIVE.containsKey(entry.getKey())) {
                continue;
            }
            Run run = entry.getValue();
            Set<Bucket> buckets = Collections.newSetFromMap(new IdentityHashMap<>());
            buckets.addAll(run.contexts);
            buckets.addAll(UNCLAIMED);
            buckets.add(run.own);
            buckets.addAll(HOSTS.getOrDefault(entry.getKey(), Set.of()));
            if (run.cohort != null && run.cohort.shared()) {
                buckets.add(run.cohort.unowned);
            }
            buckets.add(Probe.UNATTRIBUTED);
            // A cached context initialized during overlap retains that cohort's full evidence.
            List<Bucket> pending = new ArrayList<>(buckets);
            for (int at = 0; at < pending.size(); at++) {
                Cohort cohort = OWNERS.get(pending.get(at));
                if (cohort != null && cohort.shared() && cohort.mixed) {
                    for (Bucket bucket : cohort.buckets) {
                        if (buckets.add(bucket)) {
                            pending.add(bucket);
                        }
                    }
                }
            }
            Set<String> methods = new TreeSet<>();
            Set<String> files = new TreeSet<>();
            for (Bucket bucket : buckets) {
                methods.addAll(hits(bucket, names));
                files.addAll(bucket.files());
            }
            out.append(first ? "" : ",").append("{\"name\":");
            first = false;
            string(out, entry.getKey());
            // The empty key holds class-wide work. Always keep the aggregate class record.
            boolean split = !run.cases.isEmpty() && !run.ambiguous && !run.spring && !run.cohort.shared()
                    && run.contexts.isEmpty() && run.cases.values().stream().noneMatch(Bucket::crossedThreads);
            if (split) {
                out.append(",\"cases\":{\"\":");
                strings(out, projectMethods(methods));
            }
            for (var test : run.cases.entrySet()) {
                Bucket bucket = test.getValue();
                List<String> seen = hits(bucket, names);
                methods.addAll(seen);
                files.addAll(bucket.files());
                if (split) {
                    out.append(',');
                    string(out, test.getKey());
                    out.append(':');
                    strings(out, projectMethods(seen));
                }
            }
            if (split) {
                out.append('}');
            }
            out.append(",\"passed\":").append(!run.failed && (!run.aborted || run.succeeded));
            out.append(",\"spring\":").append(run.spring);
            out.append(",\"methods\":");
            strings(out, new ArrayList<>(methods));
            out.append(",\"files\":");
            strings(out, new ArrayList<>(files));
            out.append('}');
        }
        out.append("],\"dropped_methods\":");
        strings(out, new ArrayList<>(DROPPED_METHODS));
        return out.append("}\n").toString();
    }

    private static List<String> hits(Bucket bucket, String[] names) {
        List<String> methods = new ArrayList<>(bucket.invocations());
        boolean[] seen = bucket.methods();
        for (int i = 0; i < seen.length && i < names.length; i++) {
            if (seen[i]) {
                methods.add(names[i]);
            }
        }
        return methods;
    }

    private static List<String> projectMethods(java.util.Collection<String> methods) {
        return methods.stream().filter(m -> !m.startsWith(Probe.JAR)).toList();
    }

    private static void object(StringBuilder out, Properties values) {
        out.append('{');
        String separator = "";
        for (String name : values.stringPropertyNames()) {
            String value = values.getProperty(name);
            if (value != null) {
                out.append(separator);
                string(out, name);
                out.append(':');
                string(out, value);
                separator = ",";
            }
        }
        out.append('}');
    }

    private static void strings(StringBuilder out, List<String> values) {
        out.append('[');
        for (int i = 0; i < values.size(); i++) {
            if (i > 0) {
                out.append(',');
            }
            string(out, values.get(i));
        }
        out.append(']');
    }

    private static void string(StringBuilder out, String value) {
        out.append('"');
        for (int i = 0; i < value.length(); i++) {
            char c = value.charAt(i);
            switch (c) {
                case '"' -> out.append("\\\"");
                case '\\' -> out.append("\\\\");
                case '\n' -> out.append("\\n");
                case '\r' -> out.append("\\r");
                case '\t' -> out.append("\\t");
                default -> {
                    if (c < 0x20) {
                        out.append(String.format("\\u%04x", (int) c));
                    } else {
                        out.append(c);
                    }
                }
            }
        }
        out.append('"');
    }
}
