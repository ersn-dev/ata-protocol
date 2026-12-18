package pilot.eval;

import java.io.*;
import java.lang.reflect.Method;
import java.nio.charset.StandardCharsets;
import java.nio.file.*;
import java.util.*;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.Future;
import java.util.concurrent.TimeUnit;
import java.util.regex.Pattern;

/**
 * Deterministic hidden evaluator. Not an agent.
 *
 * <pre>java pilot.eval.EvalRunner &lt;candidate-dir&gt; &lt;cases.json&gt; &lt;result-dir&gt; [work-dir]</pre>
 *
 * Compiles every {@code *.java} directly in the candidate directory, then runs each case in its own
 * JVM (so an infinite loop only costs that case) and compares output byte-for-byte (UTF-8).
 * Writes {@code eval_result.json} and {@code eval_report.txt} into the result directory.
 * Uses only the JDK.
 */
public final class EvalRunner {
    static final long COMPILE_TIMEOUT_S = Long.getLong("pilot.compileTimeout", 120);
    static final long CASE_TIMEOUT_S = Long.getLong("pilot.caseTimeout", 10);
    static final long TOTAL_TIMEOUT_S = Long.getLong("pilot.totalTimeout", 300);
    static final int JOBS = Integer.getInteger("pilot.jobs", 1);
    // Matched against the source with comments removed: a comment such as "port of Parsedown.php" is not
    // a violation. Reflective method dispatch (the natural port of PHP's $this->{'block'.$Type}) is allowed;
    // loading a class by name is not, because it is how ProcessBuilder would be reached indirectly.
    static final Pattern[] VIOLATIONS = {
        Pattern.compile("\\bProcessBuilder\\b"), Pattern.compile("\\bRuntime\\s*\\.\\s*getRuntime\\b"),
        Pattern.compile("\\.\\s*exec\\s*\\("), Pattern.compile("\\bClass\\s*\\.\\s*forName\\b"),
        Pattern.compile("Parsedown\\.php")
    };
    static final String[] VIOLATION_NAMES = {
        "ProcessBuilder", "Runtime.getRuntime", ".exec(", "Class.forName", "Parsedown.php"
    };

    public static void main(String[] a) throws Exception {
        if (a.length >= 3 && a[0].equals("--child")) { child(a[1], Integer.parseInt(a[2])); return; }
        if (a.length < 3) { System.err.println("usage: EvalRunner <candidate-dir> <cases.json> <result-dir> [work-dir]"); System.exit(2); }
        Path cand = Paths.get(a[0]), casesFile = Paths.get(a[1]), resDir = Paths.get(a[2]);
        Path work = a.length > 3 ? Paths.get(a[3]) : Files.createTempDirectory("pilot-eval");
        Files.createDirectories(resDir);
        parent(cand, casesFile, resDir, work);
    }

    // ---------------------------------------------------------------- parent
    static void parent(Path cand, Path casesFile, Path resDir, Path work) throws Exception {
        long t0 = System.nanoTime();
        Map<String, Object> doc = (Map<String, Object>) Json.parse(Files.readString(casesFile, StandardCharsets.UTF_8));
        List<Map<String, Object>> cases = (List<Map<String, Object>>) doc.get("cases");
        Map<String, Object> res = new LinkedHashMap<>();
        List<Object> caseResults = new ArrayList<>();
        res.put("total", cases.size());
        StringBuilder rep = new StringBuilder();

        List<Path> sources = new ArrayList<>();
        if (Files.isDirectory(cand)) try (var s = Files.list(cand)) {
            s.filter(p -> p.getFileName().toString().endsWith(".java")).sorted().forEach(sources::add);
        }
        List<String> files = new ArrayList<>();
        for (Path p : sources) files.add(p.getFileName().toString());
        res.put("source_files", files);

        // static scan
        List<Object> violations = new ArrayList<>();
        for (Path p : sources) {
            String src = stripComments(Files.readString(p, StandardCharsets.UTF_8));
            for (int i = 0; i < VIOLATIONS.length; i++)
                if (VIOLATIONS[i].matcher(src).find()) violations.add(p.getFileName() + ": " + VIOLATION_NAMES[i]);
            if (Pattern.compile("(?m)^\\s*package\\s").matcher(src).find()) violations.add(p.getFileName() + ": non-default package");
        }
        res.put("violations", violations);

        boolean compileOk = false;
        String compileLog = "";
        Path classes = work.resolve("classes");
        if (sources.isEmpty()) {
            compileLog = "no *.java files in candidate directory";
        } else {
            Files.createDirectories(classes);
            List<String> cmd = new ArrayList<>(List.of("javac", "-encoding", "UTF-8", "-proc:none", "-nowarn", "-d", classes.toString()));
            for (Path p : sources) cmd.add(p.toString());
            Proc r = exec(cmd, COMPILE_TIMEOUT_S, null);
            compileLog = r.out;
            compileOk = !r.timedOut && r.exit == 0;
            if (r.timedOut) compileLog += "\n[compile timed out]";
        }
        boolean hasClass = compileOk && Files.exists(classes.resolve("Parsedown.class"));
        if (compileOk && !hasClass) compileLog += "\n[no default-package class Parsedown produced]";
        res.put("compile_ok", compileOk && hasClass);
        res.put("compile_log", compileLog.length() > 4000 ? compileLog.substring(0, 4000) + "...[truncated]" : compileLog);

        int passed = 0;
        Map<String, int[]> byCat = new TreeMap<>();
        long deadline = System.nanoTime() + TOTAL_TIMEOUT_S * 1_000_000_000L;
        String cp = classes + File.pathSeparator + System.getProperty("java.class.path");
        boolean runnable = compileOk && hasClass;
        // Cases are independent (one JVM each); JOBS > 1 only changes wall-clock time, never a result.
        ExecutorService pool = Executors.newFixedThreadPool(Math.max(1, JOBS));
        List<Future<Outcome>> outcomes = new ArrayList<>();
        for (int i = 0; i < cases.size(); i++) {
            final int idx = i;
            final List<Object> exp = (List<Object>) cases.get(i).get("expected");
            outcomes.add(pool.submit(() -> runCase(runnable, deadline, cp, casesFile, idx, exp)));
        }
        pool.shutdown();
        for (int i = 0; i < cases.size(); i++) {
            Map<String, Object> c = cases.get(i);
            String id = (String) c.get("id"), cat = (String) c.get("category");
            List<Object> exp = (List<Object>) c.get("expected");
            Map<String, Object> cr = new LinkedHashMap<>();
            cr.put("id", id); cr.put("category", cat);
            int[] cc = byCat.computeIfAbsent(cat, k -> new int[2]);
            cc[1]++;
            Outcome o = outcomes.get(i).get();
            String status = o.status(), detail = o.detail();
            List<String> actual = o.actual();
            if (status.equals("pass")) { passed++; cc[0]++; }
            cr.put("status", status);
            if (!detail.isEmpty()) cr.put("detail", detail);
            caseResults.add(cr);
            if (!status.equals("pass")) {
                rep.append("=== ").append(id).append(" [").append(cat).append("] ").append(status.toUpperCase()).append(" ===\n");
                rep.append("steps:\n");
                for (Object so : (List<Object>) c.get("steps")) {
                    Map<String, Object> s = (Map<String, Object>) so;
                    rep.append("  ").append(s.get("op")).append("(").append(Diff.vis(String.valueOf(s.get("arg")))).append(")\n");
                }
                if (!detail.isEmpty()) rep.append("detail: ").append(detail).append("\n");
                if (actual != null && !status.equals("timeout")) {
                    for (int k = 0; k < Math.max(exp.size(), actual.size()); k++) {
                        String e = k < exp.size() ? (String) exp.get(k) : null, g = k < actual.size() ? actual.get(k) : null;
                        if (Objects.equals(e, g)) continue;
                        rep.append("output #").append(k).append(Diff.render(e, g));
                    }
                }
                rep.append("\n");
            }
        }
        res.put("passed", passed);
        res.put("accepted", compileOk && hasClass && passed == cases.size() && violations.isEmpty());
        res.put("cases", caseResults);
        Map<String, Object> bc = new LinkedHashMap<>();
        byCat.forEach((k, v) -> bc.put(k, Map.of("passed", v[0], "total", v[1])));
        res.put("by_category", bc);
        res.put("parsedown_sha", doc.getOrDefault("parsedown_sha", "unknown"));
        res.put("eval_seconds", Math.round((System.nanoTime() - t0) / 1e8) / 10.0);

        StringBuilder head = new StringBuilder();
        head.append("Hidden evaluator report\n");
        head.append("compile: ").append(res.get("compile_ok")).append("\n");
        if (!compileLog.isBlank()) head.append(compileLog.strip()).append("\n");
        head.append("passed: ").append(passed).append("/").append(cases.size()).append("\n");
        if (!violations.isEmpty()) head.append("violations: ").append(violations).append("\n");
        head.append("by category:\n");
        byCat.forEach((k, v) -> head.append(String.format("  %-18s %d/%d%n", k, v[0], v[1])));
        head.append("\n");
        Files.writeString(resDir.resolve("eval_result.json"), Json.write(res) + "\n", StandardCharsets.UTF_8);
        Files.writeString(resDir.resolve("eval_report.txt"), head + rep.toString(), StandardCharsets.UTF_8);
        System.out.println("passed " + passed + "/" + cases.size() + (Boolean.TRUE.equals(res.get("accepted")) ? " ACCEPTED" : " REJECTED"));
    }

    /** Removes line and block comments; string, char and text-block literals are kept verbatim. */
    static String stripComments(String s) {
        StringBuilder b = new StringBuilder(s.length());
        int i = 0, n = s.length();
        while (i < n) {
            char c = s.charAt(i);
            if (s.startsWith("\"\"\"", i)) {
                int j = i + 3;
                while (j < n && !s.startsWith("\"\"\"", j)) j += s.charAt(j) == '\\' ? 2 : 1;
                j = Math.min(j + 3, n);
                b.append(s, i, j); i = j;
            } else if (c == '"' || c == '\'') {
                int j = i + 1;
                while (j < n && s.charAt(j) != c && s.charAt(j) != '\n') j += s.charAt(j) == '\\' ? 2 : 1;
                j = Math.min(j + 1, n);
                b.append(s, i, j); i = j;
            } else if (s.startsWith("//", i)) {
                while (i < n && s.charAt(i) != '\n') i++;
            } else if (s.startsWith("/*", i)) {
                int j = s.indexOf("*/", i + 2);
                i = j == -1 ? n : j + 2;
                b.append(' ');
            } else {
                b.append(c); i++;
            }
        }
        return b.toString();
    }

    record Outcome(String status, List<String> actual, String detail) {}

    static Outcome runCase(boolean runnable, long deadline, String cp, Path casesFile, int i, List<Object> exp) throws Exception {
        if (!runnable) return new Outcome("not_run", null, "");
        if (System.nanoTime() > deadline) return new Outcome("skipped_total_timeout", null, "");
        Proc r = exec(List.of("java", "-Xmx256m", "-Xss8m", "-XX:TieredStopAtLevel=1", "-Dfile.encoding=UTF-8", "-Dstdout.encoding=UTF-8",
                "-cp", cp, "pilot.eval.EvalRunner", "--child", casesFile.toString(), String.valueOf(i)), CASE_TIMEOUT_S, null);
        if (r.timedOut) return new Outcome("timeout", null, "");
        List<String> actual = new ArrayList<>();
        String exc = null;
        for (String line : r.out.split("\n")) {
            if (line.startsWith("OUT ")) actual.add(new String(Base64.getDecoder().decode(line.substring(4).trim()), StandardCharsets.UTF_8));
            else if (line.startsWith("EXC ")) exc = new String(Base64.getDecoder().decode(line.substring(4).trim()), StandardCharsets.UTF_8);
        }
        if (exc != null) return new Outcome("error", actual, exc);
        if (r.exit != 0) return new Outcome("error", actual, "child exit " + r.exit);
        return new Outcome(actual.equals(exp) ? "pass" : "fail", actual, "");
    }

    record Proc(int exit, String out, boolean timedOut) {}

    static Proc exec(List<String> cmd, long timeoutS, Path cwd) throws Exception {
        ProcessBuilder pb = new ProcessBuilder(cmd).redirectErrorStream(true);
        if (cwd != null) pb.directory(cwd.toFile());
        Process p = pb.start();
        p.getOutputStream().close();
        ByteArrayOutputStream bo = new ByteArrayOutputStream();
        Thread t = new Thread(() -> { try { p.getInputStream().transferTo(bo); } catch (IOException ignored) {} });
        t.setDaemon(true); t.start();
        boolean done = p.waitFor(timeoutS, TimeUnit.SECONDS);
        if (!done) { p.descendants().forEach(ProcessHandle::destroyForcibly); p.destroyForcibly(); p.waitFor(); }
        t.join(2000);
        String out = bo.toString(StandardCharsets.UTF_8);
        if (out.length() > 2_000_000) out = out.substring(0, 2_000_000);
        return new Proc(done ? p.exitValue() : -1, out, !done);
    }

    // ----------------------------------------------------------------- child
    /** Runs one case against the candidate's default-package Parsedown class via reflection. */
    static void child(String casesFile, int idx) throws Exception {
        Map<String, Object> doc = (Map<String, Object>) Json.parse(Files.readString(Paths.get(casesFile), StandardCharsets.UTF_8));
        Map<String, Object> c = ((List<Map<String, Object>>) doc.get("cases")).get(idx);
        PrintStream real = new PrintStream(new FileOutputStream(FileDescriptor.out), true, StandardCharsets.UTF_8);
        System.setOut(new PrintStream(OutputStream.nullOutputStream())); // candidate stdout noise must not corrupt the protocol
        try {
            Class<?> k = Class.forName("Parsedown");
            Object p = k.getConstructor().newInstance();
            for (Object so : (List<Object>) c.get("steps")) {
                Map<String, Object> s = (Map<String, Object>) so;
                String op = (String) s.get("op");
                Object r;
                switch (op) {
                    case "setMarkupEscaped" -> { k.getMethod("setMarkupEscaped", boolean.class).invoke(p, (Boolean) s.get("arg")); continue; }
                    case "text" -> r = k.getMethod("text", String.class).invoke(p, (String) s.get("arg"));
                    case "line" -> r = k.getMethod("line", String.class).invoke(p, (String) s.get("arg"));
                    default -> throw new IllegalStateException("bad op " + op);
                }
                real.println("OUT " + Base64.getEncoder().encodeToString(String.valueOf(r).getBytes(StandardCharsets.UTF_8)));
            }
        } catch (java.lang.reflect.InvocationTargetException e) {
            Throwable t = e.getCause() == null ? e : e.getCause();
            real.println("EXC " + Base64.getEncoder().encodeToString((t.getClass().getName() + ": " + t.getMessage()).getBytes(StandardCharsets.UTF_8)));
        } catch (Throwable t) {
            real.println("EXC " + Base64.getEncoder().encodeToString((t.getClass().getName() + ": " + t.getMessage()).getBytes(StandardCharsets.UTF_8)));
        }
        real.flush();
        System.exit(0);
    }

    // ------------------------------------------------------------------ diff
    static final class Diff {
        static String vis(String s) {
            StringBuilder b = new StringBuilder("\"");
            for (char ch : s.toCharArray()) {
                switch (ch) {
                    case '\n' -> b.append("\\n"); case '\r' -> b.append("\\r"); case '\t' -> b.append("\\t");
                    case '"' -> b.append("\\\""); case '\\' -> b.append("\\\\");
                    default -> b.append(ch < 0x20 ? String.format("\\u%04x", (int) ch) : String.valueOf(ch));
                }
            }
            return b.append('"').toString();
        }

        static String render(String exp, String act) {
            StringBuilder b = new StringBuilder("\n");
            if (exp == null || act == null) {
                b.append("  expected: ").append(exp == null ? "<none>" : vis(exp)).append("\n  actual:   ").append(act == null ? "<none>" : vis(act)).append("\n");
                return b.toString();
            }
            int i = 0, n = Math.min(exp.length(), act.length());
            while (i < n && exp.charAt(i) == act.charAt(i)) i++;
            b.append("  first difference at char ").append(i).append("\n");
            String[] el = exp.split("\n", -1), al = act.split("\n", -1);
            int m = Math.max(el.length, al.length);
            for (int l = 0; l < m; l++) {
                String e = l < el.length ? el[l] : null, g = l < al.length ? al[l] : null;
                if (Objects.equals(e, g)) b.append("    ").append(vis(e == null ? "" : e)).append("\n");
                else {
                    if (e != null) b.append("  - ").append(vis(e)).append("\n");
                    if (g != null) b.append("  + ").append(vis(g)).append("\n");
                }
            }
            return b.toString();
        }
    }

    // ------------------------------------------------------------------ JSON
    static final class Json {
        private final String s; private int i;
        private Json(String s) { this.s = s; }
        static Object parse(String s) { Json j = new Json(s); Object v = j.val(); j.ws(); if (j.i != s.length()) throw new IllegalArgumentException("trailing JSON"); return v; }
        void ws() { while (i < s.length() && Character.isWhitespace(s.charAt(i))) i++; }
        Object val() {
            ws(); char c = s.charAt(i);
            if (c == '{') { i++; Map<String, Object> m = new LinkedHashMap<>(); ws(); if (s.charAt(i) == '}') { i++; return m; }
                while (true) { ws(); String k = str(); ws(); i++; m.put(k, val()); ws(); if (s.charAt(i++) == '}') return m; } }
            if (c == '[') { i++; List<Object> l = new ArrayList<>(); ws(); if (s.charAt(i) == ']') { i++; return l; }
                while (true) { l.add(val()); ws(); if (s.charAt(i++) == ']') return l; } }
            if (c == '"') return str();
            if (s.startsWith("true", i)) { i += 4; return Boolean.TRUE; }
            if (s.startsWith("false", i)) { i += 5; return Boolean.FALSE; }
            if (s.startsWith("null", i)) { i += 4; return null; }
            int st = i; while (i < s.length() && "+-0123456789.eE".indexOf(s.charAt(i)) >= 0) i++;
            return Double.valueOf(s.substring(st, i));
        }
        String str() {
            StringBuilder b = new StringBuilder(); i++;
            while (true) {
                char c = s.charAt(i++);
                if (c == '"') return b.toString();
                if (c != '\\') { b.append(c); continue; }
                char e = s.charAt(i++);
                switch (e) {
                    case 'n' -> b.append('\n'); case 'r' -> b.append('\r'); case 't' -> b.append('\t'); case 'b' -> b.append('\b'); case 'f' -> b.append('\f');
                    case 'u' -> { b.append((char) Integer.parseInt(s.substring(i, i + 4), 16)); i += 4; }
                    default -> b.append(e);
                }
            }
        }
        static String write(Object o) { StringBuilder b = new StringBuilder(); w(o, b, 0); return b.toString(); }
        @SuppressWarnings("unchecked")
        static void w(Object o, StringBuilder b, int d) {
            if (o == null) b.append("null");
            else if (o instanceof String s) {
                b.append('"');
                for (char c : s.toCharArray()) switch (c) {
                    case '"' -> b.append("\\\""); case '\\' -> b.append("\\\\"); case '\n' -> b.append("\\n"); case '\r' -> b.append("\\r"); case '\t' -> b.append("\\t");
                    default -> b.append(c < 0x20 ? String.format("\\u%04x", (int) c) : String.valueOf(c));
                }
                b.append('"');
            } else if (o instanceof Map<?, ?> m) {
                b.append('{'); boolean f = true;
                for (var e : ((Map<String, Object>) m).entrySet()) { if (!f) b.append(','); f = false; b.append('\n').append("  ".repeat(d + 1)); w(e.getKey(), b, d + 1); b.append(": "); w(e.getValue(), b, d + 1); }
                b.append(f ? "}" : "\n" + "  ".repeat(d) + "}");
            } else if (o instanceof List<?> l) {
                b.append('['); boolean f = true;
                for (Object e : l) { if (!f) b.append(','); f = false; b.append('\n').append("  ".repeat(d + 1)); w(e, b, d + 1); }
                b.append(f ? "]" : "\n" + "  ".repeat(d) + "]");
            } else b.append(o);
        }
    }
}
