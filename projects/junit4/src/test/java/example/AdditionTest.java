package example;
import static org.junit.Assert.assertEquals;
import org.junit.Test;
public class AdditionTest {
    @Test public void adds() { assertEquals(3, new Calculator().add(1, 2)); }
}
