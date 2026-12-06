package com.lilac.anime.android

import android.app.Activity
import android.content.Intent
import android.os.Bundle

/**
 * The Cast SDK's notification opens its target with NEW_TASK | CLEAR_TASK, which would destroy MainActivity (and the
 * page with the player) and start it over. This activity lives in a task of its own, so only it is cleared: it brings
 * the running MainActivity to the front, which then goes back to the episode on the TV.
 */
class CastNotificationActivity : Activity() {
    companion object {
        const val ACTION_OPEN_CAST = "com.lilac.anime.android.OPEN_CAST"
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        startActivity(Intent(this, MainActivity::class.java).setAction(ACTION_OPEN_CAST).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
        finish()
    }
}
