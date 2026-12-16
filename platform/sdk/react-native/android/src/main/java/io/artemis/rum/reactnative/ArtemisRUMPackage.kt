package io.artemis.rum.reactnative

import com.facebook.react.BaseReactPackage
import com.facebook.react.bridge.NativeModule
import com.facebook.react.bridge.ReactApplicationContext
import com.facebook.react.module.model.ReactModuleInfo
import com.facebook.react.module.model.ReactModuleInfoProvider

class ArtemisRUMPackage : BaseReactPackage() {
    override fun getModule(name: String, context: ReactApplicationContext): NativeModule? = if (name == ArtemisRUMModule.NAME) ArtemisRUMModule(context) else null
    override fun getReactModuleInfoProvider() = ReactModuleInfoProvider { mapOf(ArtemisRUMModule.NAME to ReactModuleInfo(ArtemisRUMModule.NAME, ArtemisRUMModule.NAME, false, false, false, true)) }
}
