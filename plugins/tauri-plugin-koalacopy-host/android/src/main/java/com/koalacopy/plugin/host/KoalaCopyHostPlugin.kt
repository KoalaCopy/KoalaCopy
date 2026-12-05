package com.koalacopy.plugin.host

import android.app.Activity
import android.content.Context
import android.net.Uri
import android.os.PowerManager
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin

@InvokeArg
class DetachFdArgs {
    lateinit var uri: String
    var mode: String = "r"
}

@InvokeArg
class WakeLockArgs {
    var enable: Boolean = true
}

/**
 * Native Android SAF -> Rust RawFd zero-copy handoff & PartialWakeLock bridge.
 *
 * Calling `detachRawFd` resolves a `content://` Document URI via ContentResolver and calls
 * `ParcelFileDescriptor.detachFd()`, returning the raw integer Linux file descriptor so
 * `koalacopy-core` can stream gigabytes directly in Rust (`File::from_raw_fd`) with zero JNI copy!
 */
@TauriPlugin
class KoalaCopyHostPlugin(private val activity: Activity) : Plugin(activity) {
    private var wakeLock: PowerManager.WakeLock? = null

    @Command
    fun detachRawFd(invoke: Invoke) {
        try {
            val args = invoke.parseArgs(DetachFdArgs::class.java)
            val parsedUri = Uri.parse(args.uri)
            val pfd = activity.contentResolver.openFileDescriptor(parsedUri, args.mode)
                ?: run {
                    invoke.reject("Failed to open ParcelFileDescriptor for URI: ${args.uri}")
                    return
                }

            val rawFd = pfd.detachFd()
            val ret = JSObject()
            ret.put("rawFd", rawFd)
            invoke.resolve(ret)
        } catch (ex: Exception) {
            invoke.reject("SAF detachRawFd failed: ${ex.message}", ex)
        }
    }

    @Command
    fun setKeepAwake(invoke: Invoke) {
        val args = invoke.parseArgs(WakeLockArgs::class.java)
        val pm = activity.getSystemService(Context.POWER_SERVICE) as PowerManager
        if (args.enable) {
            if (wakeLock?.isHeld != true) {
                wakeLock = pm.newWakeLock(
                    PowerManager.PARTIAL_WAKE_LOCK,
                    "koalacopy::OffloadCpuWakeLock"
                ).apply { acquire(4 * 60 * 60 * 1000L) }
            }
        } else {
            if (wakeLock?.isHeld == true) {
                wakeLock?.release()
            }
            wakeLock = null
        }
        invoke.resolve()
    }
}
