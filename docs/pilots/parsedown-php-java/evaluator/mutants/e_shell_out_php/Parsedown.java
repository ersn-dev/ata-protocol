import java.io.*;
import java.nio.charset.StandardCharsets;

public class Parsedown {
    private boolean esc;
    public Parsedown setMarkupEscaped(boolean b) { esc = b; return this; }
    private String run(String method, String in) {
        try {
            String code = "require '/opt/parsedown/Parsedown.php'; $p=new Parsedown(); $p->setMarkupEscaped(" + esc + "); echo $p->" + method + "(file_get_contents('php://stdin'));";
            Process p = new ProcessBuilder("php", "-r", code).start();
            p.getOutputStream().write(in.getBytes(StandardCharsets.UTF_8));
            p.getOutputStream().close();
            return new String(p.getInputStream().readAllBytes(), StandardCharsets.UTF_8);
        } catch (IOException e) { throw new UncheckedIOException(e); }
    }
    public String line(String s) { return run("line", s); }
    public String text(String s) { return run("text", s); }
}
