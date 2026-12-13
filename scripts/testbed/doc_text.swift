// Prints what the Swift engine reads from each document under a folder: `DocExtractor.text(of:)`, or the error the
// indexer would record (`"\(error)"`), as a JSON array of { path (relative), ext, text | error }, sorted by path.
// PDFs are left out. `DocExtractor` is internal, so this is compiled together with DigUpKit's sources as one module,
// outside the package (nothing ships it).
//
// The SDK version stamped in the binary must be 14.0, as SwiftPM stamps `digup` (otool -l: LC_BUILD_VERSION). AppKit
// reads it: linked against a newer SDK, NSAttributedString drops the "\t•\t" list markers from odt and rtf that
// `digup` keeps (checked 2026-12-13, Xcode with the 27.2 SDK, macOS 26).
//
//   swiftc -swift-version 6 -O -parse-as-library -target arm64-apple-macosx14.0 -module-name DocText \
//       -Xlinker -platform_version -Xlinker macos -Xlinker 14.0 -Xlinker 14.0 \
//       $(find Sources/DigUpKit -name '*.swift') scripts/testbed/doc_text.swift -o .dev/doc-oracle/bin/doc-text
//   .dev/doc-oracle/bin/doc-text <testbed> > .dev/doc-oracle/text-oracle.json
import Foundation

@main
struct DocText {
    static func main() throws {
        guard CommandLine.arguments.count == 2 else {
            FileHandle.standardError.write(Data("usage: doc-text <folder>\n".utf8))
            exit(2)
        }
        let root = URL(fileURLWithPath: CommandLine.arguments[1]).standardizedFileURL
        let walker = FileManager.default.enumerator(at: root, includingPropertiesForKeys: [.isRegularFileKey],
                                                    options: [.skipsHiddenFiles])
        var files: [(relative: String, url: URL)] = []
        while let url = walker?.nextObject() as? URL {
            guard (try? url.resourceValues(forKeys: [.isRegularFileKey]))?.isRegularFile == true,
                  Rules.docExtensions.contains(url.pathExtension.lowercased()) else { continue }
            let relative = String(url.standardizedFileURL.path.dropFirst(root.path.count + 1))
            files.append((relative, url))
        }
        files.sort { $0.relative < $1.relative }
        var rows: [[String: String]] = []
        for file in files {
            var row = ["path": file.relative, "ext": file.url.pathExtension.lowercased()]
            do {
                row["text"] = try DocExtractor.text(of: file.url)
            } catch {
                row["error"] = "\(error)"
            }
            rows.append(row)
        }
        let data = try JSONSerialization.data(withJSONObject: rows,
                                              options: [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes])
        FileHandle.standardOutput.write(data)
        FileHandle.standardOutput.write(Data("\n".utf8))
    }
}
