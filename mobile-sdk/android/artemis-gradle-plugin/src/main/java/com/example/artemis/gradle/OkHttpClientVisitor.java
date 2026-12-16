package com.example.artemis.gradle;

import org.objectweb.asm.ClassVisitor;
import org.objectweb.asm.MethodVisitor;
import org.objectweb.asm.Opcodes;

/**
 * OkHttpClient(Builder) is where every client is made ({@code OkHttpClient()},
 * {@code Builder.build()}, {@code newBuilder().build()}), and it copies the
 * builder's interceptors. Right after its super() call, before that copy, it
 * now calls {@code ArtemisOkHttp.instrument(builder)}, which adds the
 * interceptor once.
 */
public final class OkHttpClientVisitor extends ClassVisitor {
    static final String CLIENT = "okhttp3.OkHttpClient";
    static final String CONSTRUCTOR = "(Lokhttp3/OkHttpClient$Builder;)V";
    static final String HOOK = "com/example/artemis/mobile/ArtemisOkHttp";

    public OkHttpClientVisitor(ClassVisitor next) {
        super(Opcodes.ASM9, next);
    }

    @Override
    public MethodVisitor visitMethod(int access, String name, String descriptor, String signature, String[] exceptions) {
        MethodVisitor mv = super.visitMethod(access, name, descriptor, signature, exceptions);
        if (!"<init>".equals(name) || !CONSTRUCTOR.equals(descriptor)) return mv;
        // Not AdviceAdapter: it needs expanded frames, which AGP does not promise.
        return new MethodVisitor(Opcodes.ASM9, mv) {
            private boolean done;

            @Override
            public void visitMethodInsn(int opcode, String owner, String method, String desc, boolean isInterface) {
                super.visitMethodInsn(opcode, owner, method, desc, isInterface);
                if (!done && opcode == Opcodes.INVOKESPECIAL && "<init>".equals(method) && "java/lang/Object".equals(owner)) {
                    done = true;
                    super.visitVarInsn(Opcodes.ALOAD, 1);
                    super.visitMethodInsn(Opcodes.INVOKESTATIC, HOOK, "instrument", CONSTRUCTOR, false);
                }
            }

            @Override
            public void visitMaxs(int maxStack, int maxLocals) {
                super.visitMaxs(Math.max(maxStack, 1), maxLocals);
            }
        };
    }
}
