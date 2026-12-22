package sieve.agent;

import java.util.List;
import java.util.Set;
import org.junit.platform.engine.FilterResult;
import org.junit.platform.engine.TestDescriptor;
import org.junit.platform.engine.TestSource;
import org.junit.platform.engine.support.descriptor.ClassSource;
import org.junit.platform.engine.support.descriptor.MethodSource;
import org.junit.platform.launcher.PostDiscoveryFilter;

/**
 * Drops the test classes whose records show that no change can affect them. JUnit removes only
 * excluded leaves, so tests are matched by the classes that contain them, all of which must be
 * unchanged, and emptied classes are pruned.
 */
public final class Filter implements PostDiscoveryFilter {
    @Override
    public FilterResult apply(TestDescriptor descriptor) {
        try {
            TestSource source = descriptor.getSource().orElse(null);
            String name = source instanceof ClassSource c ? c.getClassName()
                    : source instanceof MethodSource m ? m.getClassName() : null;
            if (name != null && State.enabled()) {
                String top = State.top(name);
                Set<String> skip = State.skip();
                List<String> classes = skip.contains(top) ? Nodes.classes(descriptor) : List.of(top);
                if (skip.containsAll(classes)) {
                    classes.forEach(State::dropped);
                    return FilterResult.excluded("sieve: unchanged test record");
                }
                if (State.testMethods() && source instanceof MethodSource m && name.equals(top)) {
                    String key = name + "#" + m.getMethodName();
                    if (skip.contains(key) && ordinary(m, descriptor.getUniqueId().toString())) {
                        State.droppedMethod(key);
                        return FilterResult.excluded("sieve: unchanged test method");
                    }
                }
            }
        } catch (RuntimeException error) {
            State.error("filter: " + error);
        }
        return FilterResult.included(null);
    }

    static boolean ordinary(MethodSource source, String id) {
        return id.equals("[engine:junit-jupiter]/[class:" + source.getClassName()
                + "]/[method:" + source.getMethodName() + "()]");
    }
}
