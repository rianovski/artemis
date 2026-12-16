package com.example.artemis.gradle;

import java.io.File;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.HttpURLConnection;
import java.net.URI;
import java.net.URLEncoder;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.util.zip.GZIPOutputStream;
import org.gradle.api.DefaultTask;
import org.gradle.api.file.RegularFileProperty;
import org.gradle.api.provider.Property;
import org.gradle.api.tasks.Input;
import org.gradle.api.tasks.InputFile;
import org.gradle.api.tasks.Internal;
import org.gradle.api.tasks.PathSensitive;
import org.gradle.api.tasks.PathSensitivity;
import org.gradle.api.tasks.TaskAction;
import org.gradle.work.DisableCachingByDefault;

/**
 * Sends a release build's R8 mapping to Artemis Insight with the app's key, so
 * crash stacks read with class, method and line and no pipeline step publishes
 * it. Runs right after R8; a failure is a warning, never a failed build.
 */
@DisableCachingByDefault(because = "uploads")
public abstract class ArtemisUploadMappingTask extends DefaultTask {
    @InputFile
    @PathSensitive(PathSensitivity.NONE)
    public abstract RegularFileProperty getMapping();

    @Internal
    public abstract Property<String> getAppKey();

    @Input
    public abstract Property<String> getBuildId();

    @Input
    public abstract Property<String> getUrl();

    @TaskAction
    public void upload() {
        File mapping = getMapping().get().getAsFile();
        String build = getBuildId().get();
        try {
            int status = send(mapping, build);
            if (status == 201) {
                getLogger().lifecycle("Artemis: R8 mapping of build {} uploaded", build);
            } else {
                getLogger().warn("Artemis: the R8 mapping was not uploaded (HTTP {}); crash stacks of build {} stay obfuscated", status, build);
            }
        } catch (Exception e) {
            getLogger().warn("Artemis: the R8 mapping was not uploaded ({}); crash stacks of build {} stay obfuscated", e.getMessage(), build);
        }
    }

    private int send(File mapping, String build) throws Exception {
        String query = "?type=r8&build=" + URLEncoder.encode(build, StandardCharsets.UTF_8.name());
        HttpURLConnection c = (HttpURLConnection) URI.create(getUrl().get() + query).toURL().openConnection();
        c.setRequestMethod("POST");
        c.setDoOutput(true);
        c.setConnectTimeout(30_000);
        c.setReadTimeout(600_000);
        c.setChunkedStreamingMode(1 << 16);
        c.setRequestProperty("Content-Type", "application/gzip");
        c.setRequestProperty("X-Artemis-App-Key", getAppKey().get());
        c.setRequestProperty("User-Agent", "artemis-gradle-plugin");
        try (InputStream in = Files.newInputStream(mapping.toPath());
             OutputStream out = new GZIPOutputStream(c.getOutputStream(), 1 << 16)) {
            byte[] buf = new byte[1 << 16];
            for (int n; (n = in.read(buf)) > 0; ) out.write(buf, 0, n);
        }
        int status = c.getResponseCode();
        c.disconnect();
        return status;
    }
}
