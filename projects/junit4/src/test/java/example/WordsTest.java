package example;
import static org.junit.Assert.assertEquals;
import org.junit.BeforeClass;
import org.junit.Test;
public class WordsTest {
    private static String joined;
    @BeforeClass public static void prepare() { joined = Words.join("a", "b"); }
    @Test public void joins() { assertEquals("a b", joined); }
}
