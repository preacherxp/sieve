package sieve.probe;

import java.util.Iterator;
import java.util.Set;

/**
 * What the agent does when tests run without the JUnit Platform: JUnit 4 and TestNG under
 * Surefire, Failsafe or Gradle. Called through {@link Probe}, which every class loader sees.
 */
public interface Hooks {
    /** The test classes of a Surefire run that must run. */
    Set<Object> select(Set<Object> classes);

    /** The same for a fork that Surefire feeds one class at a time. */
    Iterator<Object> remaining(Iterator<Object> classes);

    /** Whether Gradle may pass over a test class. */
    boolean drop(Object definition);

    /** A JUnit 4 runner is created for a class, or starts to run it. */
    void started(Object runner);

    void finished(Object runner);

    /** This thread prepares, runs and cleans up a node of the JUnit Platform's test tree. */
    void nodeStarted(Object task, Object descriptor);

    void nodeFinished(Object task);

    void failed(Object failure);

    /** A TestNG instance is about to run. */
    void testng(Object testng);

    /** Every test handed to this JVM so far has run. */
    void flush();
}
