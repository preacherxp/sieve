package sieve.agent;

import java.util.Optional;
import org.junit.platform.engine.TestExecutionResult;
import org.junit.platform.engine.TestSource;
import org.junit.platform.engine.support.descriptor.ClassSource;
import org.junit.platform.engine.support.descriptor.MethodSource;
import org.junit.platform.launcher.TestExecutionListener;
import org.junit.platform.launcher.TestIdentifier;
import org.junit.platform.launcher.TestPlan;

/** Attributes probe hits to the running top-level test class and records its outcome. */
public final class Listener implements TestExecutionListener {
    private volatile TestPlan plan;
    private boolean split;

    @Override
    public void testPlanExecutionStarted(TestPlan testPlan) {
        plan = testPlan;
        if (State.testMethods()) {
            var config = testPlan.getConfigurationParameters();
            split = !config.getBoolean("junit.jupiter.execution.parallel.enabled").orElse(false)
                    && config.get("junit.jupiter.testinstance.lifecycle.default").orElse("per_method")
                            .equalsIgnoreCase("per_method");
        }
    }

    @Override
    public void executionStarted(TestIdentifier id) {
        if (!State.enabled()) {
            return;
        }
        if (id.getSource().orElse(null) instanceof ClassSource c && id.isContainer()) {
            String top = State.top(c.getClassName());
            State.classStarted(top);
            // Avoid collecting and shipping per-method hits for mixed test classes.
            if (split) {
                for (TestIdentifier child : plan.getChildren(id)) {
                    if (child.isContainer() || !(child.getSource().orElse(null) instanceof MethodSource m)
                            || !Filter.ordinary(m, child.getUniqueId())) {
                        State.classOnly(top);
                        break;
                    }
                }
            }
        } else if (split && !id.isContainer() && id.getSource().orElse(null) instanceof MethodSource m
                && Filter.ordinary(m, id.getUniqueId())) {
            State.methodStarted(m.getClassName(), m.getMethodName());
        }
    }

    @Override
    public void executionFinished(TestIdentifier id, TestExecutionResult result) {
        if (!State.enabled()) {
            return;
        }
        String name = owner(id);
        TestExecutionResult.Status status = result.getStatus();
        if (status == TestExecutionResult.Status.ABORTED && name != null) {
            State.aborted(State.top(name));
        } else if (status != TestExecutionResult.Status.SUCCESSFUL) {
            State.failed(name == null ? null : State.top(name));
        } else if (!id.isContainer() && name != null) {
            State.succeeded(State.top(name));
        }
        // Parameterized and repeated tests are containers too, with a method source.
        if (id.isContainer() && id.getSource().orElse(null) instanceof ClassSource c) {
            State.classFinished(State.top(c.getClassName()));
        } else if (split && !id.isContainer() && id.getSource().orElse(null) instanceof MethodSource m
                && Filter.ordinary(m, id.getUniqueId())) {
            State.methodFinished(m.getClassName(), m.getMethodName());
        }
    }

    @Override
    public void testPlanExecutionFinished(TestPlan testPlan) {
        State.flush();
    }

    private String owner(TestIdentifier id) {
        TestPlan plan = this.plan;
        for (Optional<TestIdentifier> at = Optional.of(id); at.isPresent(); at = plan == null ? Optional.empty() : plan.getParent(at.get())) {
            String name = className(at.get().getSource());
            if (name != null) {
                return name;
            }
        }
        return null;
    }

    private static String className(Optional<TestSource> source) {
        if (source.isEmpty()) {
            return null;
        }
        if (source.get() instanceof ClassSource c) {
            return c.getClassName();
        }
        if (source.get() instanceof MethodSource m) {
            return m.getClassName();
        }
        return null;
    }
}
