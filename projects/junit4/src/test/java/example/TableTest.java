package example;
import static org.junit.Assert.assertEquals;
import java.util.Arrays;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.junit.runners.Parameterized;
/** The runner calls {@link #sums} before any test starts. */
@RunWith(Parameterized.class)
public class TableTest {
    @Parameterized.Parameters
    public static Iterable<Object[]> sums() {
        return Arrays.asList(new Object[][] {{1, new Calculator().add(0, 1)}, {2, new Calculator().add(1, 1)}});
    }
    private final int expected;
    private final int sum;
    public TableTest(int expected, int sum) { this.expected = expected; this.sum = sum; }
    @Test public void matches() { assertEquals(expected, sum); }
}
