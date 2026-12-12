# Keep JNI entry-point classes and all native methods (liblilac_rust.so, liblilacllama.so, libwhisperjni.so, liblilacglplayer.so)
-keep class com.lilac.anime.android.RustNative { *; }
-keep class com.lilac.anime.android.LlamaNative { *; }
-keep class com.lilac.anime.android.WhisperNative { *; }
-keep class com.lilac.anime.android.player.NativeGlBridge { *; }
-keepclasseswithmembernames,includedescriptorclasses class * {
    native <methods>;
}

# Keep Google Cast OptionsProvider referenced by class name in AndroidManifest.xml
-keep public class com.lilac.anime.android.CastOptionsProvider {
    public <init>();
    *;
}

# Keep WebView @JavascriptInterface bridges (HiddenWebViewManager.EvalBridge)
-keepattributes JavascriptInterface,Annotation
-keepclassmembers class * {
    @android.webkit.JavascriptInterface <methods>;
}
-keep class com.lilac.anime.android.HiddenWebViewManager$EvalBridge { *; }

# LiteRT-LM / LiteRT: JNI looks these classes, their fields and callbacks up by name (liblitertlm_jni.so, libLiteRt.so)
-keep class com.google.ai.edge.litertlm.** { *; }
-keep class com.google.ai.edge.litert.** { *; }
-dontwarn com.google.ai.edge.litertlm.**
-dontwarn com.google.ai.edge.litert.**
