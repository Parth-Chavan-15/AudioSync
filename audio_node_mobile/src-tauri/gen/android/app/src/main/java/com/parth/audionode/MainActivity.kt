package com.parth.audionode

import android.os.Bundle

class MainActivity : TauriActivity() {

    companion object {
        init {
            // Must load BEFORE Rust.kt's static initializer runs so libc++_shared is
            // already in global process memory before libaudio_node_mobile_lib.so loads.
            System.loadLibrary("c++_shared")
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
    }
}
