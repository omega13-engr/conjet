import Foundation

/// An explicit host-folder authorization. Loading does not require the volume to
/// be mounted; saving validates access and stores the canonical directory.
public struct ConjetSharedDirectory: Codable, Equatable, Sendable {
    public var path: String
    public var readOnly: Bool

    public init(path: String, readOnly: Bool) {
        self.path = path
        self.readOnly = readOnly
    }

    public func validated() throws -> Self {
        guard path.hasPrefix("/"), !path.utf8.contains(0),
              !path.contains("\n"), !path.contains("\r") else {
            throw ConjetError.invalidArgument("Shared folder must be an absolute directory path without control characters")
        }
        let url = URL(fileURLWithPath: path).standardizedFileURL.resolvingSymlinksInPath()
        guard url.path != "/" else {
            throw ConjetError.invalidArgument("Sharing the filesystem root is not allowed; select a specific folder")
        }
        do {
            let values = try url.resourceValues(forKeys: [.isDirectoryKey, .isReadableKey, .isWritableKey])
            guard values.isDirectory == true, values.isReadable == true,
                  readOnly || values.isWritable == true else {
                throw ConjetError.invalidArgument("Shared folder is not an accessible directory with the requested permissions")
            }
        } catch {
            throw ConjetError.invalidArgument("Cannot share \(path): \(error.localizedDescription). Check that the folder is mounted and grant folder access in System Settings > Privacy & Security")
        }
        return Self(path: url.path, readOnly: readOnly)
    }

    public static func validated(_ entries: [Self]) throws -> [Self] {
        var paths = Set<String>()
        return try entries.map { entry in
            let canonical = try entry.validated()
            guard paths.insert(canonical.path).inserted else {
                throw ConjetError.invalidArgument("Shared folder is already configured: \(canonical.path)")
            }
            return canonical
        }
    }
}
