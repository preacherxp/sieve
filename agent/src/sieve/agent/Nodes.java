package sieve.agent;

import org.junit.platform.engine.TestDescriptor;
import org.junit.platform.engine.support.descriptor.ClassSource;
import org.junit.platform.engine.support.descriptor.MethodSource;

/** Which test class a JUnit Platform node belongs to. On its own, as only the platform can load it. */
final class Nodes {
    private Nodes() {}

    /** As {@link Listener}, the nearest class counts; a suite or a subclass may contain it. */
    static void started(Object task, Object descriptor) {
        String owner = null;
        boolean within = false;
        for (TestDescriptor at = (TestDescriptor) descriptor; at != null; at = at.getParent().orElse(null)) {
            Object source = at.getSource().orElse(null);
            String name = source instanceof ClassSource c ? State.top(c.getClassName())
                    : source instanceof MethodSource m ? State.top(m.getClassName()) : null;
            if (owner == null) {
                owner = name;
            }
            within |= name != null && !name.equals(owner);
        }
        State.nodeStarted(task, owner, within);
    }
}
