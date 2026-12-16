package com.example.artemis.mobile

import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag

/** Keeps a composable out of the session replay (a placeholder is recorded instead). */
fun Modifier.artemisHidden(): Modifier = this.then(Modifier.testTag(ArtemisMobile.HIDDEN_TAG_PREFIX))
