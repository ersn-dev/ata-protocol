public class Parsedown {
    private boolean esc;
    public Parsedown setMarkupEscaped(boolean b) { esc = b; return this; }
    public String line(String s) { return esc ? s.replace("<", "&lt;") : s; }
    public String text(String s) { return "<p>" + line(s.trim()) + "</p>"; }
}
