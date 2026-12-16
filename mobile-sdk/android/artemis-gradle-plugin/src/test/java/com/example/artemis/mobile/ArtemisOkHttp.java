package com.example.artemis.mobile;

import okhttp3.Interceptor;
import okhttp3.OkHttpClient;

/** Stands in for the library's hook: adds a marker interceptor once. */
public final class ArtemisOkHttp {
    public static final class Marker implements Interceptor {
        @Override
        public okhttp3.Response intercept(Chain chain) throws java.io.IOException {
            return chain.proceed(chain.request());
        }
    }

    public static void instrument(OkHttpClient.Builder builder) {
        for (Interceptor i : builder.interceptors()) if (i.getClass().getName().equals(Marker.class.getName())) return;
        builder.addInterceptor(new Marker());
    }
}
