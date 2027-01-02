import app.airhand.android.core.Native;
import java.io.BufferedReader;
import java.io.InputStreamReader;
import java.lang.reflect.Modifier;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.util.stream.Collectors;

// Compare the APK's dynamic exports (nm -j on stdin) with the actual Kotlin
// bytecode. Exercise JNI using the same Rust crate built for the host JVM:
// an Android .so uses Bionic and cannot be loaded by the Linux runner.
class AndroidBridge {
    public static void main(String[] args) {
        var exports = new BufferedReader(new InputStreamReader(System.in)).lines()
            .filter(name -> name.startsWith("Java_")).collect(Collectors.toSet());
        int count = exports.size();
        String prefix = "Java_" + Native.class.getName().replace('.', '_') + "_";
        for (var method : Native.class.getDeclaredMethods()) {
            if (!Modifier.isNative(method.getModifiers())) continue;
            if (!Modifier.isStatic(method.getModifiers()) || !exports.remove(prefix + method.getName())) {
                throw new AssertionError("Expected a matching static JNI export for " + method);
            }
        }
        if (count == 0 || !exports.isEmpty()) throw new AssertionError("Unexpected JNI exports: " + exports);

        if (Native.protocolVersion() <= 0 || Native.checkFingerprint("ab".repeat(32)) != null
                || Native.checkFingerprint("invalid") == null) {
            throw new AssertionError("Invalid protocol version or fingerprint result");
        }
        long screen = Native.screenCreate(80, 24);
        try {
            var frame = ByteBuffer.wrap(Native.screenFrame(screen, true)).order(ByteOrder.LITTLE_ENDIAN);
            if (frame.getShort() != 80 || frame.getShort() != 24) throw new AssertionError("Frame size");
            String action = "{\"op\":\"paste\",\"text\":\"你好\",\"enter\":true}";
            if (!"{\"data\":\"你好\\r\"}".equals(Native.screenAction(screen, action))) {
                throw new AssertionError("Terminal paste round-trip");
            }
        } finally {
            Native.screenRelease(screen);
        }
        if (Native.screenFrame(screen, false) != null) throw new AssertionError("Stale screen handle");
        checkHost();
        System.out.println("Verified " + count + " JNI exports and host JVM round-trips");
    }

    // No capture or network connection is required to initialize each pairing
    // gate. Both registrations must be reachable through the same JNI handle.
    private static void checkHost() {
        long host = Native.hostStart("""
            {"version":"test","displays":[],"codecs":["h264"],"input":false,"relays":[
              {"server":"127.0.0.1:1","token":"home"},
              {"server":"127.0.0.1:2","token":"work"}]}
            """);
        try {
            boolean home = false, work = false;
            for (int i = 0; i < 16 && !(home && work); i++) {
                String event = Native.hostPollEvent(host, 100);
                if (event == null || !event.contains("\"type\":\"pairing\"")) continue;
                home |= event.contains("\"server\":\"127.0.0.1:1\"") && event.contains("\"token\":\"home\"");
                work |= event.contains("\"server\":\"127.0.0.1:2\"") && event.contains("\"token\":\"work\"");
            }
            if (!home || !work) throw new AssertionError("Missing scoped pairing event");
            Native.hostCall(host, """
                {"op":"setRelays","relays":[{"server":"127.0.0.1:2","token":"work"}]}
                """);
            Native.hostCall(host, """
                {"op":"newPairingCode","server":"127.0.0.1:2","token":"work"}
                """);
            try {
                Native.hostCall(host, """
                    {"op":"kickAll","server":"127.0.0.1:1","token":"home"}
                    """);
                throw new AssertionError("Removed relay still accepted commands");
            } catch (IllegalArgumentException expected) {
                // A stale scoped kick must not turn into a global one.
            }
        } finally {
            Native.hostStop(host);
        }
        if (Native.hostPollEvent(host, 0) != null) throw new AssertionError("Stale host handle");
    }
}
