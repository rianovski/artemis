package com.example.artemis.gradle;

import com.android.build.api.instrumentation.AsmClassVisitorFactory;
import com.android.build.api.instrumentation.ClassContext;
import com.android.build.api.instrumentation.ClassData;
import com.android.build.api.instrumentation.InstrumentationParameters;
import org.objectweb.asm.ClassVisitor;

/** Rewrites okhttp3.OkHttpClient only: every client is built through its constructor. */
public abstract class OkHttpVisitorFactory implements AsmClassVisitorFactory<InstrumentationParameters.None> {
    @Override
    public ClassVisitor createClassVisitor(ClassContext context, ClassVisitor next) {
        return new OkHttpClientVisitor(next);
    }

    @Override
    public boolean isInstrumentable(ClassData data) {
        return OkHttpClientVisitor.CLIENT.equals(data.getClassName());
    }
}
