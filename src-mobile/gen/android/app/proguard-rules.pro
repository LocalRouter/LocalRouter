# Rust finds these by name: src-mobile/src/lib.rs.
-keepclasseswithmembernames,includedescriptorclasses class * {
    native <methods>;
}
-keepclassmembers class ai.localrouter.app.WatchService {
    public static void show(java.lang.String);
}
