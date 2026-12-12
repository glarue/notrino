// Usage: png-pixel.swift <png> <x> <y>  -> prints "r g b a" (0-255), top-left origin.
import AppKit

let args = CommandLine.arguments
guard args.count == 4, let x = Int(args[2]), let y = Int(args[3]),
      let rep = NSBitmapImageRep(data: (try? Data(contentsOf: URL(fileURLWithPath: args[1]))) ?? Data()),
      x >= 0, y >= 0, x < rep.pixelsWide, y < rep.pixelsHigh,
      let c = rep.colorAt(x: x, y: y)?.usingColorSpace(.sRGB)
else {
    FileHandle.standardError.write(Data("usage: png-pixel.swift <png> <x> <y>\n".utf8))
    exit(2)
}
func b(_ v: CGFloat) -> Int { Int((v * 255).rounded()) }
print(b(c.redComponent), b(c.greenComponent), b(c.blueComponent), b(c.alphaComponent))
