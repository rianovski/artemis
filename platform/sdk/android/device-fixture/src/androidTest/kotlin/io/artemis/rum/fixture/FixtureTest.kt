package io.artemis.rum.fixture

import androidx.compose.ui.test.junit4.createAndroidComposeRule
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import org.junit.Assert.*
import org.junit.Rule
import org.junit.Test

class FixtureTest {
    @get:Rule val compose = createAndroidComposeRule<FixtureActivity>()
    @Test fun viewsAndComposeActionsHonorConsentAndRevoke() {
        compose.runOnUiThread {
            assertFalse(compose.activity.rum.stats().consent)
            compose.activity.viewAction.performClick(); assertEquals(0, compose.activity.rum.stats().queuedEvents)
            compose.activity.consent.isChecked = true
            assertTrue(compose.activity.rum.stats().consent)
            compose.activity.viewAction.performClick()
        }
        compose.onNodeWithText("Record Compose action").performClick()
        compose.runOnUiThread {
            assertTrue(compose.activity.rum.stats().queuedEvents >= 4)
            assertFalse(compose.activity.rum.screen("SECRET_CANARY_visible_person@example.invalid"))
            compose.activity.consent.isChecked = false
            assertEquals(0, compose.activity.rum.stats().queuedEvents)
            compose.activity.viewAction.performClick(); assertEquals(0, compose.activity.rum.stats().queuedEvents)
        }
        compose.onNodeWithText("Record Compose action").performClick()
        compose.runOnUiThread { assertEquals(0, compose.activity.rum.stats().queuedEvents) }
    }
}
