// Reads the flight recordings of a run and writes what every thread did in short, for fast-anything's scan. The
// CLI runs it as  java Recording.java <folder> <out.json>. Not meant to be run by hand.
import java.io.*;
import java.nio.charset.StandardCharsets;
import java.nio.file.*;
import java.time.*;
import java.util.*;
import jdk.jfr.consumer.*;

public class Recording {
    static final Map<String, Integer> frames = new LinkedHashMap<>();
    static final Map<List<Integer>, Integer> stacks = new LinkedHashMap<>();
    static final Map<String, Integer> paths = new LinkedHashMap<>();

    public static void main(String[] args) throws Exception {
        List<Path> files = new ArrayList<>();
        try (DirectoryStream<Path> found = Files.newDirectoryStream(Path.of(args[0]), "*.jfr")) { for (Path p : found) files.add(p); }
        Collections.sort(files);
        List<String> unreadable = new ArrayList<>();
        try (PrintWriter out = new PrintWriter(Files.newBufferedWriter(Path.of(args[1]), StandardCharsets.UTF_8))) {
            out.print("{\"runs\":[");
            String comma = "";
            for (Path file : files) {
                StringBuilder run = new StringBuilder();
                try { read(file, run); } catch (IOException e) { unreadable.add(String.valueOf(e.getMessage())); continue; }
                out.print(comma);
                out.print(run);
                comma = ",";
            }
            out.print("],\"frames\":" + texts(frames.keySet()) + ",\"stacks\":" + stacks.keySet() + ",\"paths\":" + texts(paths.keySet())
                + ",\"unreadable\":" + texts(unreadable) + "}");
        }
    }

    /** One JVM: its spans as [what, thread, start, nanoseconds, stack, path], the start from the first event. */
    static void read(Path file, StringBuilder out) throws IOException {
        List<long[]> spans = new ArrayList<>();
        long from = Long.MAX_VALUE, to = Long.MIN_VALUE, collecting = 0;
        try (RecordingFile recording = new RecordingFile(file)) {
            while (recording.hasMoreEvents()) {
                RecordedEvent e = recording.readEvent();
                long start = nanos(e.getStartTime()), length = Math.max(0, e.getDuration().toNanos());
                from = Math.min(from, start);
                to = Math.max(to, start + length);
                String type = e.getEventType().getName();
                if (type.equals("jdk.GarbageCollection")) collecting += e.getDuration("sumOfPauses").toNanos();
                int what = switch (type) {
                    case "jdk.ExecutionSample" -> 0;
                    case "jdk.NativeMethodSample" -> 1;
                    case "jdk.ThreadSleep" -> 2;
                    case "jdk.JavaMonitorEnter" -> 3;
                    case "jdk.JavaMonitorWait", "jdk.ThreadPark" -> 4;
                    case "jdk.FileRead" -> 5;
                    case "jdk.FileWrite", "jdk.FileForce" -> 6;
                    case "jdk.SocketRead", "jdk.SocketWrite" -> 7;
                    case "jdk.ProcessStart" -> 8;
                    default -> -1;
                };
                if (what < 0 || e.getStackTrace() == null) continue;
                RecordedThread thread = what < 2 ? e.getThread("sampledThread") : e.getThread();
                if (thread == null) continue;
                // The whole file was read when a read came to its end.
                String path = what == 5 || what == 6 ? e.getString("path") : what == 8 ? e.getString("command") : null;
                boolean whole = what != 5 || e.getBoolean("endOfFile");
                spans.add(new long[] {what, thread.getId(), start, length, stack(e.getStackTrace()),
                    path == null ? -1 : paths.computeIfAbsent(path, p -> paths.size()), whole ? 1 : 0});
            }
        }
        if (from > to) from = to = 0;
        spans.sort(Comparator.comparingLong(s -> s[2]));
        out.append("{\"seconds\":").append((to - from) / 1e9).append(",\"collecting\":").append(collecting / 1e9).append(",\"from\":").append(from).append(",\"spans\":[");
        for (int i = 0; i < spans.size(); i++) {
            long[] s = spans.get(i);
            s[2] -= from;
            out.append(i == 0 ? "" : ",").append(Arrays.toString(s));
        }
        out.append("]}");
    }

    static long nanos(Instant at) { return at.getEpochSecond() * 1_000_000_000L + at.getNano(); }

    static int stack(RecordedStackTrace trace) {
        List<Integer> path = new ArrayList<>();
        for (RecordedFrame f : trace.getFrames()) {
            RecordedMethod m = f.getMethod();
            if (m == null) continue;
            String name = m.getType().getName() + "." + m.getName() + ":" + Math.max(0, f.getLineNumber());
            path.add(frames.computeIfAbsent(name, n -> frames.size()));
        }
        return stacks.computeIfAbsent(path, p -> stacks.size());
    }

    static String texts(Collection<String> all) {
        StringJoiner out = new StringJoiner(",", "[", "]");
        for (String s : all) {
            StringBuilder b = new StringBuilder("\"");
            for (char c : s.toCharArray()) b.append(c == '"' || c == '\\' || c < 0x20 ? String.format("\\u%04x", (int) c) : String.valueOf(c));
            out.add(b.append('"'));
        }
        return out.toString();
    }
}
