package com.artemisrumrnfixture

class FrameTestActivity : android.app.Activity() {
    override fun onCreate(state: android.os.Bundle?) {
        super.onCreate(state)
        setContentView(android.widget.FrameLayout(this))
    }
}
