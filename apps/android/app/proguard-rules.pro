# Keep Rust JNI entrypoints and Kotlin callback interfaces invoked from libnn_jni.so
-keep class dev.nnremote.android.NNCoreJni {
    native <methods>;
    public *;
}

-keep interface dev.nnremote.android.ControllerCallback {
    *;
}
-keep class * implements dev.nnremote.android.ControllerCallback {
    public void onVideoFrame(long, long, int, boolean, int, int, int, int, byte[]);
    public void onClipboardText(java.lang.String);
    public void onCursorShape(int, boolean, boolean);
}

-keep interface dev.nnremote.android.HostCallback {
    *;
}
-keep class * implements dev.nnremote.android.HostCallback {
    public void onSubscribe(long, int);
    public void onUnsubscribe(long);
    public void onKeyFrameRequested(long);
    public void onRemoteInput(int, int, int, float, float, float, float, java.lang.String);
    public void onClipboardText(java.lang.String);
    public void onBitrateTarget(int, int);
}

-keep class dev.nnremote.android.NNRemoteAccessibilityService {
    *;
}
-keep class dev.nnremote.android.ScreenShareHostService {
    *;
}
