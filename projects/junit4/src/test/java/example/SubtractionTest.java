package example;
import static org.junit.Assert.assertEquals;
import org.junit.Before;
import org.junit.Test;
import org.junit.runner.Description;
import org.junit.runner.RunWith;
import org.junit.runner.Runner;
import org.junit.runner.notification.RunNotifier;
import org.junit.runners.BlockJUnit4ClassRunner;
@RunWith(SubtractionTest.Delegating.class)
public class SubtractionTest {
    private int result;
    @Before public void prepare() { result = new Calculator().subtract(3, 2); }
    @Test public void subtracts() { assertEquals(1, result); }

    /** Like Mockito's runner, it runs the tests through an object that is no {@link Runner}. */
    public static class Delegating extends Runner {
        private final Strict strict;
        public Delegating(Class<?> type) throws Exception { strict = new Strict(new BlockJUnit4ClassRunner(type)); }
        @Override public Description getDescription() { return strict.runner.getDescription(); }
        @Override public void run(RunNotifier notifier) { strict.run(notifier); }
    }

    static class Strict {
        final Runner runner;
        Strict(Runner runner) { this.runner = runner; }
        public void run(RunNotifier notifier) { runner.run(notifier); }
    }
}
