# Keep MainActivity and SyncForegroundService entrypoints called by Android / Rust JNI
-keep class com.parth.audionode.MainActivity {
    public <init>(...);
    *;
}
-keep class com.parth.audionode.SyncForegroundService {
    public <init>(...);
    public static void start(android.content.Context);
    public static void stop(android.content.Context);
}
