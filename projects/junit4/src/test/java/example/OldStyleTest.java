package example;
import junit.framework.TestCase;
public class OldStyleTest extends TestCase {
    public void testJoin() { assertEquals("c d", Words.join("c", "d")); }
}
