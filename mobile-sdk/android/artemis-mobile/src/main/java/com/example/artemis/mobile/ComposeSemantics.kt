package com.example.artemis.mobile

import android.view.View
import androidx.compose.ui.semantics.getOrNull

/**
 * Compose screens through their semantics tree (`ViewRootForTest`, public
 * API): what a tap hit, and (for the replay) what each node shows. Only
 * touched when Compose is on the classpath.
 */
internal object ComposeSemantics {
    val available: Boolean by lazy {
        try {
            Class.forName("androidx.compose.ui.platform.ViewRootForTest")
            true
        } catch (_: Throwable) {
            false
        }
    }

    fun isComposeRoot(v: View): Boolean = available && Impl.isRoot(v)

    fun targetAt(hit: View, x: Float, y: Float): ActionTracker.Target? {
        if (!available) return null
        return try {
            var v: View? = hit
            while (v != null && !Impl.isRoot(v)) v = v.parent as? View
            v?.let { Impl.targetAt(it, x, y) }
        } catch (_: Throwable) {
            null
        }
    }

    /** One semantics node as the replay needs it, in window pixels. */
    class Node(
        val id: Int,
        val left: Float,
        val top: Float,
        val right: Float,
        val bottom: Float,
        val text: String?,
        val editable: Boolean,
        val password: Boolean,
        val role: String,
        val contentDescription: String?,
        val isImage: Boolean,
        val testTag: String?,
        val hidden: Boolean,
        val children: List<Node>,
    )

    fun tree(root: View): Node? {
        if (!available) return null
        return try {
            Impl.tree(root)
        } catch (_: Throwable) {
            null
        }
    }

    private object Impl {
        fun isRoot(v: View) = v is androidx.compose.ui.platform.ViewRootForTest

        private fun owner(v: View) = (v as androidx.compose.ui.platform.ViewRootForTest).semanticsOwner

        fun targetAt(root: View, x: Float, y: Float): ActionTracker.Target? {
            var best: androidx.compose.ui.semantics.SemanticsNode? = null
            fun walk(n: androidx.compose.ui.semantics.SemanticsNode) {
                val b = n.boundsInWindow
                if (x < b.left || x > b.right || y < b.top || y > b.bottom) return
                if (n.config.contains(androidx.compose.ui.semantics.SemanticsActions.OnClick)) best = n
                n.children.forEach { walk(it) }
            }
            walk(owner(root).rootSemanticsNode)
            val n = best ?: return ActionTracker.Target("", "Composable", false)
            return ActionTracker.Target(nameOf(n), roleOf(n).ifEmpty { "Composable" }, true)
        }

        private fun roleOf(n: androidx.compose.ui.semantics.SemanticsNode): String =
            n.config.getOrNull(androidx.compose.ui.semantics.SemanticsProperties.Role)?.toString() ?: ""

        private fun nameOf(n: androidx.compose.ui.semantics.SemanticsNode): String {
            val c = n.config
            c.getOrNull(androidx.compose.ui.semantics.SemanticsProperties.TestTag)?.let { if (it.isNotBlank()) return it }
            c.getOrNull(androidx.compose.ui.semantics.SemanticsProperties.ContentDescription)
                ?.joinToString(" ")?.takeIf { it.isNotBlank() }?.let { return Redact.text(it, 64) }
            val role = roleOf(n)
            if (TargetFinder.roleIsButton(role)) {
                c.getOrNull(androidx.compose.ui.semantics.SemanticsProperties.Text)
                    ?.joinToString(" ") { it.text }?.takeIf { it.isNotBlank() }?.let { return Redact.text(it, 64) }
            }
            return role.ifEmpty { "Composable" }
        }

        fun tree(root: View): Node {
            return node(owner(root).unmergedRootSemanticsNode)
        }

        private fun node(n: androidx.compose.ui.semantics.SemanticsNode): Node {
            val c = n.config
            val b = n.boundsInWindow
            val p = androidx.compose.ui.semantics.SemanticsProperties
            val text = c.getOrNull(p.EditableText)?.text
                ?: c.getOrNull(p.Text)?.joinToString(" ") { it.text }
            val tag = c.getOrNull(p.TestTag)
            return Node(
                id = n.id,
                left = b.left, top = b.top, right = b.right, bottom = b.bottom,
                text = text,
                editable = c.contains(p.EditableText),
                password = c.contains(p.Password),
                role = roleOf(n),
                contentDescription = c.getOrNull(p.ContentDescription)?.joinToString(" "),
                isImage = roleOf(n) == "Image",
                testTag = tag,
                hidden = tag != null && tag.startsWith(ArtemisMobile.HIDDEN_TAG_PREFIX),
                children = n.children.map { node(it) },
            )
        }
    }
}
