package sieve.agent;

import java.util.ArrayList;
import java.util.BitSet;
import java.util.List;
import java.util.Random;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.Future;
import sieve.probe.Bucket;
import sieve.probe.Probe;

/** Compares what buckets hold with a plain model, over switches, owners, and growing arrays. */
public final class ProbeModel {
    private static final int IDS = 20_000;

    public static void main(String[] args) throws Exception {
        if (Runtime.version().feature() >= 19) {
            threadIds();
        }
        ExecutorService pool = Executors.newFixedThreadPool(4);
        Random random = new Random(7);
        List<Bucket> buckets = new ArrayList<>();
        List<BitSet> expected = new ArrayList<>();
        for (int round = 0; round < 400; round++) {
            // One class at a time: any thread's work is its own, whoever owns the thread.
            Bucket owner = random.nextBoolean() ? new Bucket() : null;
            Probe.own(owner);
            for (int next = 0; next < 2; next++) {
                Bucket single = new Bucket();
                Probe.switchTo(single);
                BitSet all = hits(random);
                BitSet other = hits(random);
                Future<?> worker = pool.submit(() -> run(other));
                run(all);
                worker.get();
                all.or(other);
                buckets.add(single);
                expected.add(all);
            }

            // Overlapping classes: each thread's work is its owner's, or nobody's.
            Bucket unowned = new Bucket();
            Probe.unowned = unowned;
            Probe.switchTo(Probe.PER_THREAD);
            BitSet nobody = new BitSet();
            // This thread kept its owner from before the classes overlapped.
            BitSet kept = hits(random);
            run(kept);
            if (owner == null) {
                nobody.or(kept);
            } else {
                buckets.add(owner);
                expected.add(kept);
            }
            Probe.own(null);
            List<Future<?>> threads = new ArrayList<>();
            for (int thread = 0; thread < 4; thread++) {
                Bucket first = new Bucket();
                Bucket second = new Bucket();
                BitSet one = hits(random);
                BitSet two = hits(random);
                BitSet three = hits(random);
                nobody.or(three);
                buckets.addAll(List.of(first, second));
                BitSet both = (BitSet) one.clone();
                both.or(three);
                expected.addAll(List.of(both, two));
                threads.add(pool.submit(() -> {
                    Probe.own(first);
                    run(one);
                    Probe.own(second);
                    run(two);
                    Probe.own(first);
                    run(three);
                    Probe.own(null);
                    run(three);
                }));
            }
            for (Future<?> thread : threads) {
                thread.get();
            }
            buckets.add(unowned);
            expected.add(nobody);
        }
        pool.shutdown();
        for (int at = 0; at < buckets.size(); at++) {
            BitSet seen = new BitSet();
            boolean[] methods = buckets.get(at).methods();
            for (int id = 0; id < methods.length; id++) {
                seen.set(id, methods[id]);
            }
            if (!seen.equals(expected.get(at))) {
                throw new AssertionError("bucket " + at + " holds " + seen.cardinality() + " methods, not " + expected.get(at).cardinality());
            }
        }
    }

    /** The class the agent loads on Java 19+ in place of the compiled one. */
    private static void threadIds() throws Exception {
        String name = "sieve.probe.ThreadKey";
        byte[] bytes;
        try (var in = Probe.class.getResourceAsStream("ThreadKey.class")) {
            bytes = Transformer.threadIds(in.readAllBytes());
        }
        Class<?> key = new ClassLoader(null) {
            @Override
            protected Class<?> findClass(String asked) {
                return defineClass(name, bytes, 0, bytes.length);
            }
        }.loadClass(name);
        var of = key.getDeclaredMethod("of", Thread.class);
        of.setAccessible(true);
        Thread thread = Thread.currentThread();
        long id = (long) Thread.class.getMethod("threadId").invoke(thread);
        if ((int) of.invoke(null, thread) != (int) id) {
            throw new AssertionError("ThreadKey does not use thread ids");
        }
    }

    /** Mostly low ids, which buckets share, and sometimes some beyond the first array. */
    private static BitSet hits(Random random) {
        BitSet ids = new BitSet();
        int range = random.nextInt(4) == 0 ? IDS : 200;
        for (int i = 0; i < 40; i++) {
            ids.set(random.nextInt(range));
        }
        return ids;
    }

    private static void run(BitSet ids) {
        // A second pass could repair what the first one lost.
        ids.stream().forEach(id -> {
            Probe.hit(id);
            Probe.hit(id);
        });
    }
}
