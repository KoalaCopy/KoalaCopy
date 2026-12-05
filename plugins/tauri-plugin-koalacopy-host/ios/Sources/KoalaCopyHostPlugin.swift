import Foundation
import Tauri
import UIKit

struct KeepAwakeArgs: Decodable {
    let enable: Bool
}

struct ScopedUrlArgs: Decodable {
    let fileUrl: String
}

/// Native iOS / iPadOS bridge managing `SecurityScopedResource` tokens for external
/// USB-C SD card readers / PSSDs and disabling auto-lock during long offloads.
class KoalaCopyHostPlugin: Plugin {
    private var activeScopedUrls: [String: URL] = [:]

    @objc public func setKeepAwake(_ invoke: Invoke) throws {
        let args = try invoke.parseArgs(KeepAwakeArgs.self)
        DispatchQueue.main.async {
            UIApplication.shared.isIdleTimerDisabled = args.enable
            invoke.resolve()
        }
    }

    @objc public func beginScopedAccess(_ invoke: Invoke) throws {
        let args = try invoke.parseArgs(ScopedUrlArgs.self)
        guard let url = URL(string: args.fileUrl) else {
            invoke.reject("Invalid file URL: \(args.fileUrl)")
            return
        }
        let granted = url.startAccessingSecurityScopedResource()
        if granted {
            activeScopedUrls[args.fileUrl] = url
        }
        invoke.resolve([
            "posixPath": url.path,
            "securityScopedGranted": granted
        ])
    }

    @objc public func endScopedAccess(_ invoke: Invoke) throws {
        let args = try invoke.parseArgs(ScopedUrlArgs.self)
        if let url = activeScopedUrls.removeValue(forKey: args.fileUrl) {
            url.stopAccessingSecurityScopedResource()
        }
        invoke.resolve()
    }
}

@_cdecl("init_plugin_koalacopy_host")
func initPlugin() -> Plugin {
    return KoalaCopyHostPlugin()
}
