# Keep MainActivity, SyncForegroundService, and AudioCaptureEngine entrypoints called by Android / Rust JNI
-keep class com.parth.audionode.MainActivity {
    public <init>(...);
    *;
}
-keep class com.parth.audionode.SyncForegroundService {
    public <init>(...);
    public static void start(android.content.Context);
    public static void startMode(android.content.Context, java.lang.String);
    public static void startMediaProjectionCapture(android.content.Context, int, android.content.Intent);
    public static void stop(android.content.Context);
}
-keep class com.parth.audionode.AudioCaptureEngine {
    *;
}
