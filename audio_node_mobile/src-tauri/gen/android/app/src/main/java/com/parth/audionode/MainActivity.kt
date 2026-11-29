package com.parth.audionode

import android.os.Bundle

class MainActivity : TauriActivity() {

    companion object {
        init {
            // Must load BEFORE Rust.kt's static initializer runs!
            // This guarantees the C++ ABI is in global memory before the Rust .so loads.
            System.loadLibrary("c++_shared")
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
    }
}