package sieve.agent;

import java.lang.reflect.InvocationHandler;
import java.lang.reflect.Method;
import java.lang.reflect.Proxy;
import java.util.ArrayList;
import java.util.Iterator;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.NoSuchElementException;
import java.util.Set;
import sieve.probe.Hooks;

/**
 * Observes and drops the test classes of JUnit 4 and TestNG. Uses reflection only: the
 * libraries live in the test's class loaders, in many versions. An exception reaches
 * {@code Probe}, which then keeps the run's records out.
 */
final class Runners implements Hooks {
    /**
     * The JUnit Platform runs the tests, so {@link Filter} and {@link Listener} do the work,
     * also for JUnit 4 classes under the Vintage engine.
     */
    static volatile boolean platform;

    private static boolean active() {
        return State.enabled() && !platform;
    }

    @Override
    public Set<Object> select(Set<Object> classes) {
        if (!active()) {
            return classes;
        }
        Set<Object> kept = new LinkedHashSet<>();
        for (Object type : classes) {
            if (!dropped(((Class<?>) type).getName())) {
                kept.add(type);
            }
        }
        return kept;
    }

    @Override
    public Iterator<Object> remaining(Iterator<Object> classes) {
        if (!active()) {
            return classes;
        }
        return new Iterator<>() {
            private Object next;

            @Override
            public boolean hasNext() {
                while (next == null && classes.hasNext()) {
                    Object type = classes.next();
                    next = dropped(((Class<?>) type).getName()) ? null : type;
                }
                return next != null;
            }

            @Override
            public Object next() {
                if (!hasNext()) {
                    throw new NoSuchElementException();
                }
                Object type = next;
                next = null;
                return type;
            }
        };
    }

    @Override
    public boolean drop(Object definition) {
        if (!active()) {
            return false;
        }
        Method name;
        try {
            name = definition.getClass().getMethod("getTestClassName");
        } catch (NoSuchMethodException error) {
            return false; // Tests defined by files other than classes.
        }
        return dropped((String) call(name, definition));
    }

    private static boolean dropped(String name) {
        String top = State.top(name);
        if (!State.skip().contains(top)) {
            return false;
        }
        State.dropped(top);
        return true;
    }

    @Override
    public void started(Object runner) {
        Class<?> type = active() ? tested(runner) : null;
        if (type != null) {
            String name = State.top(type.getName());
            State.nodeStarted(runner, name, List.of());
            State.classStarted(name);
        }
    }

    @Override
    public void finished(Object runner) {
        Class<?> type = active() ? tested(runner) : null;
        if (type != null) {
            State.classFinished(State.top(type.getName()));
            State.nodeFinished(runner);
        }
    }

    @Override
    public void nodeStarted(Object task, Object descriptor) {
        if (State.enabled()) {
            Nodes.started(task, descriptor);
        }
    }

    @Override
    public void nodeFinished(Object task) {
        if (State.enabled()) {
            State.nodeFinished(task);
        }
    }

    @Override
    public void failed(Object failure) {
        if (active()) {
            Object description = call(failure, "org.junit.runner.notification.Failure", "getDescription");
            Class<?> type = (Class<?>) call(description, "org.junit.runner.Description", "getTestClass");
            State.failedRunning(type == null ? null : State.top(type.getName()));
        }
    }

    /**
     * The class a runner tests, or null for a suite put together by the build tool and for an
     * object that only helps a runner, such as those of Mockito.
     */
    private static Class<?> tested(Object runner) {
        if (runner instanceof Class<?> type) {
            return type;
        }
        Class<?> type = runner.getClass();
        while (type != null && !type.getName().equals("org.junit.runner.Runner")) {
            type = type.getSuperclass();
        }
        if (type == null) {
            return null;
        }
        Object description = call(runner, "org.junit.runner.Runner", "getDescription");
        return description == null ? null : (Class<?>) call(description, "org.junit.runner.Description", "getTestClass");
    }

    @Override
    public void testng(Object testng) {
        if (!active()) {
            return;
        }
        ClassLoader loader = testng.getClass().getClassLoader();
        List<Class<?>> types = new ArrayList<>();
        try {
            for (String name : new String[] {"IClassListener", "ITestListener", "IConfigurationListener"}) {
                types.add(Class.forName("org.testng." + name, false, loader));
            }
        } catch (ClassNotFoundException old) {
            return; // Before TestNG 6.9.10: unobserved, so every test runs.
        }
        InvocationHandler listener = (proxy, method, arguments) -> {
            switch (method.getName()) {
                case "hashCode":
                    return System.identityHashCode(proxy);
                case "equals":
                    return proxy == arguments[0];
                case "toString":
                    return "sieve";
                default:
                    if (method.isDefault() && method.getReturnType() != void.class) {
                        return InvocationHandler.invokeDefault(proxy, method, arguments);
                    }
                    if (arguments != null && arguments.length == 1) {
                        testngEvent(method.getName(), arguments[0]);
                    }
                    return null;
            }
        };
        Object proxy = Proxy.newProxyInstance(loader, types.toArray(Class<?>[]::new), listener);
        for (Class<?> type = testng.getClass(); type != null; type = type.getSuperclass()) {
            if (type.getName().equals("org.testng.TestNG")) {
                try {
                    call(type.getMethod("addListener", Object.class), testng, proxy);
                } catch (NoSuchMethodException error) {
                    throw new IllegalStateException(error);
                }
            }
        }
    }

    private static void testngEvent(String event, Object source) {
        try {
            switch (event) {
                case "onBeforeClass" -> State.classStarted(realClass(source));
                case "onAfterClass" -> State.classFinished(realClass(source));
                case "onTestFailure", "onTestSkipped", "onTestFailedButWithinSuccessPercentage", "onTestFailedWithTimeout",
                        "onConfigurationFailure", "onConfigurationSkip" ->
                    State.failedRunning(realClass(call(source, "org.testng.ITestResult", "getTestClass")));
                default -> { }
            }
        } catch (RuntimeException error) {
            State.error("TestNG " + event + ": " + error);
        }
    }

    private static String realClass(Object type) {
        return type == null ? null : State.top(((Class<?>) call(type, "org.testng.IClass", "getRealClass")).getName());
    }

    @Override
    public void flush() {
        if (active()) {
            State.flush();
        }
    }

    /** Calls a method through the public type declaring it: implementations may be private. */
    private static Object call(Object target, String type, String method) {
        List<Class<?>> pending = new ArrayList<>(List.of(target.getClass()));
        for (int at = 0; at < pending.size(); at++) {
            Class<?> next = pending.get(at);
            if (next.getName().equals(type)) {
                try {
                    return call(next.getMethod(method), target);
                } catch (NoSuchMethodException error) {
                    throw new IllegalStateException(error);
                }
            }
            if (next.getSuperclass() != null) {
                pending.add(next.getSuperclass());
            }
            pending.addAll(List.of(next.getInterfaces()));
        }
        throw new IllegalStateException(target.getClass().getName() + " is no " + type);
    }

    private static Object call(Method method, Object target, Object... arguments) {
        try {
            return method.invoke(target, arguments);
        } catch (ReflectiveOperationException error) {
            throw new IllegalStateException(method + ": " + error, error);
        }
    }
}
