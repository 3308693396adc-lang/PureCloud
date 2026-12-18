# CloudGlass Android Release R8 / ProGuard Keep Rules
# 兼容 AGP 9 / R8 Full Mode：严格保留所有反射实例化入口、ML Kit 组件注册器、DataTransport、Startup Initializer、WebView JSBridge 与 Tauri JNI 桥接

-keepattributes *Annotation*,Signature,InnerClasses,EnclosingMethod,SourceFile,LineNumberTable

# 1. 修复 R8 Full Mode 删除 Firebase/ML Kit ComponentRegistrar 无参构造函数导致冷启动 0ms 崩溃的问题
-keep class com.google.firebase.components.ComponentRegistrar { *; }
-keep class * implements com.google.firebase.components.ComponentRegistrar {
    public <init>();
    public *** getComponents();
}
-keep class com.google.mlkit.common.internal.CommonComponentRegistrar { *; }
-keep class com.google.mlkit.common.internal.MlKitInitProvider { *; }
-keep class com.google.mlkit.common.internal.MlKitComponentDiscoveryService { *; }
-keep class com.google.mlkit.vision.documentscanner.** { *; }

# 2. 保留 Google DataTransport BackendFactory 与 GMS 组件（供 ML Kit 内部反射加载）
-keep class com.google.android.datatransport.runtime.backends.BackendFactory { *; }
-keep class * implements com.google.android.datatransport.runtime.backends.BackendFactory {
    public <init>();
    public *** create(...);
}
-keep class com.google.android.datatransport.cct.CctBackendFactory { *; }
-keep class com.google.android.datatransport.runtime.backends.TransportBackendDiscovery { *; }
-keep class com.google.android.datatransport.runtime.scheduling.jobscheduling.** { *; }
-keep class com.google.android.gms.common.moduleinstall.** { *; }
-keep class com.google.android.gms.common.api.GoogleApiActivity { *; }
-dontwarn com.google.android.gms.**
-dontwarn com.google.mlkit.**

# 3. 保留 AndroidX Startup Initializer 实现类及其无参构造函数
-keep class * implements androidx.startup.Initializer {
    public <init>();
    public *** create(...);
    public *** dependencies();
}

# 4. 保留 CloudGlass WebView JavascriptInterface 及所有原生入口类与 Tauri JNI 桥接
-keepclassmembers class * {
    @android.webkit.JavascriptInterface <methods>;
}
-keep class com.cloudglass.app.MainActivity { *; }
-keep class com.cloudglass.app.MainActivity$CloudGlassNativeBridge { *; }
-keep class com.cloudglass.app.NativeVideoPlayerOverlay { *; }
-keep class com.cloudglass.app.NativeVideoPlayerOverlay$* { *; }
-keep class com.cloudglass.app.CinemaVideoSurfaceView { *; }
-keep class com.cloudglass.app.CinemaVideoSurfaceView$* { *; }
-keep class com.cloudglass.app.CinemaAudioDspProcessor { *; }
-keep class com.cloudglass.app.CinemaAudioDspProcessor$* { *; }
-keep class com.cloudglass.app.CinemaSeekBar { *; }
-keep class com.cloudglass.app.CinemaSeekBar$* { *; }
-keep class com.cloudglass.app.CinemaMiniSlider { *; }
-keep class com.cloudglass.app.CinemaVectorIconView { *; }
-keep class com.cloudglass.app.CinemaIcon { *; }
-keep class com.cloudglass.app.CornerSelectCardDrawable { *; }
-keep class com.cloudglass.app.FilterThumbGenerator { *; }
-keep class com.cloudglass.app.OpenListForegroundService { *; }
-keep class com.cloudglass.app.YoutubeChallengeSolverServer { *; }
-keep class com.cloudglass.app.YoutubeChallengeSolverServer$* { *; }
-keep class com.cloudglass.app.AndroidVpnState { *; }
-keep class com.cloudglass.app.TauriActivity { *; }
-keep class com.cloudglass.app.WryActivity { *; }
-keep class com.cloudglass.app.Rust { *; }
-keep class com.cloudglass.app.RustWebView* { *; }
-keep class com.cloudglass.app.RustWebChromeClient* { *; }
-keep class com.cloudglass.app.Ipc* { *; }
-keep class com.cloudglass.app.Logger* { *; }
-keep class com.cloudglass.app.PermissionHelper { *; }
-keep class app.tauri.** { *; }

# 5. 保留 AndroidX Media3 (ExoPlayer) 与 Jellyfin FFmpeg 音频软解扩展反射入口与 JNI 方法
-keep class androidx.media3.decoder.ffmpeg.** { *; }
-keep class org.jellyfin.media3.** { *; }
-keep class androidx.media3.exoplayer.hls.** { *; }
-keep class androidx.media3.extractor.** { *; }
-keep class androidx.media3.exoplayer.DefaultRenderersFactory { *; }
-keepclassmembers class * implements androidx.media3.exoplayer.Renderer {
    public <init>(...);
}
-dontwarn androidx.media3.**
-dontwarn org.jellyfin.media3.**
