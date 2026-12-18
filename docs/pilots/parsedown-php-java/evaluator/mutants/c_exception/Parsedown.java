public class Parsedown {
    public Parsedown setMarkupEscaped(boolean b) { return this; }
    public String line(String s) { return s; }
    public String text(String s) { throw new IllegalStateException("boom"); }
}
