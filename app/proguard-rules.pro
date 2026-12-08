# Keep JNI entry-point classes and all native methods (liblilac_rust.so, liblilacllama.so, libwhisperjni.so)
-keep class com.lilac.anime.android.RustNative { *; }
-keep class com.lilac.anime.android.LlamaNative { *; }
-keep class com.lilac.anime.android.WhisperNative { *; }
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
