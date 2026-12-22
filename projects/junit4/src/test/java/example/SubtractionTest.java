package example;
import static org.junit.Assert.assertEquals;
import org.junit.Before;
import org.junit.Test;
public class SubtractionTest {
    private int result;
    @Before public void prepare() { result = new Calculator().subtract(3, 2); }
    @Test public void subtracts() { assertEquals(1, result); }
}
