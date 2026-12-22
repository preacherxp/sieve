package sieve.agent;

import java.util.ArrayList;
import java.util.List;
import org.junit.platform.engine.TestDescriptor;
import org.junit.platform.engine.support.descriptor.ClassSource;
import org.junit.platform.engine.support.descriptor.MethodSource;

/** Which test classes a JUnit Platform node belongs to. On its own, as only the platform can load it. */
final class Nodes {
    private Nodes() {}

    /**
     * The top-level classes from the nearest to the outermost. More than one for the classes of
     * a suite, and for a {@code @Nested} class that a subclass inherits from its base class.
     */
    static List<String> classes(TestDescriptor descriptor) {
        List<String> names = new ArrayList<>();
        for (TestDescriptor at = descriptor; at != null; at = at.getParent().orElse(null)) {
            Object source = at.getSource().orElse(null);
            String name = source instanceof ClassSource c ? State.top(c.getClassName())
                    : source instanceof MethodSource m ? State.top(m.getClassName()) : null;
            if (name != null) {
                names.remove(name);
                names.add(name);
            }
        }
        return names;
    }

    /** The outermost class counts, and shares with the classes within it. */
    static void started(Object task, Object descriptor) {
        List<String> names = classes((TestDescriptor) descriptor);
        int last = names.size() - 1;
        State.nodeStarted(task, last < 0 ? null : names.get(last), last < 0 ? names : names.subList(0, last));
    }
}
