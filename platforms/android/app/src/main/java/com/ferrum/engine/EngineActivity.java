package com.ferrum.engine;

import android.app.NativeActivity;
import android.os.Bundle;

/**
 * NativeActivity host for the Rust engine (stage 8 skeleton).
 *
 * The native entry point (android_main, provided by the game crate /
 * window layer) receives the ANativeWindow and drives the facade with
 * SURFACE_ANDROID. Loading the Vulkan backend here keeps the library
 * resident for the runtime loader's dlopen probe as well.
 */
public class EngineActivity extends NativeActivity {
    static {
        System.loadLibrary("ferrum_backend_vulkan");
    }

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        // TODO(engine): notify the Rust side about surface creation/destruction
        // via the ANativeWindow lifecycle callbacks registered in android_main.
    }
}
