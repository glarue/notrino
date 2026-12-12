// Usage: make-app-icon.swift <iconset-dir>
// Renders docs/brand/notrino-mark.svg into the ten PNGs of a macOS iconset,
// inset so the icon leaves the standard transparent margin.
import AppKit

let root = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
let svgPath = root.appendingPathComponent("docs/brand/notrino-mark.svg").path

func fail(_ message: String) -> Never {
    FileHandle.standardError.write(Data("make-app-icon: \(message)\n".utf8))
    exit(1)
}

guard CommandLine.arguments.count == 2 else { fail("usage: make-app-icon.swift <iconset-dir>") }
let outDir = URL(fileURLWithPath: CommandLine.arguments[1])
guard let svg = NSImage(contentsOfFile: svgPath), svg.size.width > 0 else {
    fail("NSImage cannot read \(svgPath)")
}

let sizes: [(name: String, px: Int)] = [
    ("icon_16x16", 16), ("icon_16x16@2x", 32),
    ("icon_32x32", 32), ("icon_32x32@2x", 64),
    ("icon_128x128", 128), ("icon_128x128@2x", 256),
    ("icon_256x256", 256), ("icon_256x256@2x", 512),
    ("icon_512x512", 512), ("icon_512x512@2x", 1024),
]

try FileManager.default.createDirectory(at: outDir, withIntermediateDirectories: true)
for (name, px) in sizes {
    guard let blank = NSBitmapImageRep(
        bitmapDataPlanes: nil, pixelsWide: px, pixelsHigh: px, bitsPerSample: 8,
        samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
        colorSpaceName: .calibratedRGB, bytesPerRow: 0, bitsPerPixel: 0)
    else { fail("cannot allocate \(px) px bitmap") }
    blank.size = NSSize(width: px, height: px)  // 1 point per pixel
    guard let ctx = NSGraphicsContext(bitmapImageRep: blank) else { fail("no graphics context") }
    NSGraphicsContext.saveGraphicsState()
    NSGraphicsContext.current = ctx
    ctx.imageInterpolation = .high
    let inset = CGFloat(px) * 100 / 1024
    svg.draw(in: NSRect(x: inset, y: inset, width: CGFloat(px) - 2 * inset, height: CGFloat(px) - 2 * inset))
    NSGraphicsContext.restoreGraphicsState()
    // The SVG's sRGB values land in the bytes unchanged; retag, not convert.
    guard let rep = blank.retagging(with: .sRGB) else { fail("cannot tag bitmap as sRGB") }
    guard let png = rep.representation(using: .png, properties: [:]) else { fail("PNG encode failed") }
    try png.write(to: outDir.appendingPathComponent("\(name).png"))
}
