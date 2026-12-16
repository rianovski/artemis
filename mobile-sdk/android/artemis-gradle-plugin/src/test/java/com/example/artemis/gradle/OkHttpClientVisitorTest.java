package com.example.artemis.gradle;

import static org.junit.Assert.assertEquals;

import java.io.InputStream;
import java.lang.reflect.Method;
import java.util.List;
import org.junit.Test;
import org.objectweb.asm.ClassReader;
import org.objectweb.asm.ClassWriter;

public class OkHttpClientVisitorTest {
    /** Loads okhttp3 and the hook itself, with OkHttpClient rewritten as the plugin does. */
    static final class Rewriting extends ClassLoader {
        Rewriting(ClassLoader parent) {
            super(parent);
        }

        @Override
        protected Class<?> loadClass(String name, boolean resolve) throws ClassNotFoundException {
            if (!name.startsWith("okhttp3.") && !name.startsWith("com.example.artemis.mobile.")) return super.loadClass(name, resolve);
            synchronized (getClassLoadingLock(name)) {
                Class<?> c = findLoadedClass(name);
                if (c != null) return c;
                try (InputStream in = getParent().getResourceAsStream(name.replace('.', '/') + ".class")) {
                    byte[] bytes = in.readAllBytes();
                    if (name.equals(OkHttpClientVisitor.CLIENT)) {
                        ClassReader reader = new ClassReader(bytes);
                        ClassWriter writer = new ClassWriter(reader, ClassWriter.COMPUTE_MAXS);
                        reader.accept(new OkHttpClientVisitor(writer), 0);
                        bytes = writer.toByteArray();
                    }
                    return defineClass(name, bytes, 0, bytes.length);
                } catch (Exception e) {
                    throw new ClassNotFoundException(name, e);
                }
            }
        }
    }

    private static int markers(Object client) throws Exception {
        Method interceptors = client.getClass().getMethod("interceptors");
        int n = 0;
        for (Object i : (List<?>) interceptors.invoke(client)) if (i.getClass().getSimpleName().equals("Marker")) n++;
        return n;
    }

    @Test
    public void everyClientGetsTheInterceptorOnce() throws Exception {
        ClassLoader loader = new Rewriting(getClass().getClassLoader());
        Class<?> clientClass = loader.loadClass("okhttp3.OkHttpClient");
        Object plain = clientClass.getConstructor().newInstance();
        assertEquals("new OkHttpClient()", 1, markers(plain));
        Object builder = clientClass.getMethod("newBuilder").invoke(plain);
        Object rebuilt = builder.getClass().getMethod("build").invoke(builder);
        assertEquals("newBuilder().build() keeps one", 1, markers(rebuilt));
        Object fresh = loader.loadClass("okhttp3.OkHttpClient$Builder").getConstructor().newInstance();
        assertEquals("Builder().build()", 1, markers(fresh.getClass().getMethod("build").invoke(fresh)));
    }
}
