package com.example.artemis.gradle;

import com.android.build.api.artifact.SingleArtifact;
import org.gradle.api.Project;

/** Kept apart from ArtemisPlugin so its configuration logic loads without AGP (tests). */
final class MappingUpload {
    private MappingUpload() {}

    /** artemisUpload<Variant>Mapping, run right after the variant's R8 task. */
    static void register(Project project, com.android.build.api.variant.ApplicationVariant variant, String key, String build, String url) {
        String name = variant.getName();
        String cap = Character.toUpperCase(name.charAt(0)) + name.substring(1);
        var task = project.getTasks().register("artemisUpload" + cap + "Mapping", ArtemisUploadMappingTask.class, t -> {
            t.setGroup("artemis");
            t.setDescription("Uploads the " + name + " build's R8 mapping to Artemis Insight");
            t.getMapping().set(variant.getArtifacts().get(SingleArtifact.OBFUSCATION_MAPPING_FILE.INSTANCE));
            t.getAppKey().set(key);
            t.getBuildId().set(build);
            t.getUrl().set(url);
        });
        project.getTasks().matching(t -> t.getName().equals("minify" + cap + "WithR8")).configureEach(t -> t.finalizedBy(task));
    }
}
