import CoreGraphics
import Foundation
import ImageIO
import UniformTypeIdentifiers

// Generates Huma's macOS AppIcon (.icns or .iconset) and Menu Bar template icons
// from the canonical transparent RGBA Huma bird line-art PNG (`assets/logo.png`).
//
// Usage:
//   swift generate-icon.swift [--logo <assets/logo.png>] --out <AppIcon.icns | AppIcon.iconset>
//                             [--menubar-dir <Resources-dir>] [--preview <preview-1024.png>]
//   swift generate-icon.swift <output-iconset-dir>   (legacy positional mode)

struct GeneratorOptions {
    let logoPath: String
    let outPath: String?
    let menubarDir: String?
    let previewPath: String?
}

struct IconSpec {
    let filename: String
    let pixels: Int
}

struct MenuBarSpec {
    let filename: String
    let pixels: Int
    let marginPx: CGFloat
    let blackPoint: Double
    let whitePoint: Double
}

struct ExtractedLogoMask {
    let width: Int
    let height: Int
    let alpha: [UInt8] // tightly cropped alpha mask, row-major top-down
    let opticalShiftXFraction: CGFloat // subtle horizontal optical balance shift
}

let appIconSpecs: [IconSpec] = [
    IconSpec(filename: "icon_16x16.png", pixels: 16),
    IconSpec(filename: "icon_16x16@2x.png", pixels: 32),
    IconSpec(filename: "icon_32x32.png", pixels: 32),
    IconSpec(filename: "icon_32x32@2x.png", pixels: 64),
    IconSpec(filename: "icon_128x128.png", pixels: 128),
    IconSpec(filename: "icon_128x128@2x.png", pixels: 256),
    IconSpec(filename: "icon_256x256.png", pixels: 256),
    IconSpec(filename: "icon_256x256@2x.png", pixels: 512),
    IconSpec(filename: "icon_512x512.png", pixels: 512),
    IconSpec(filename: "icon_512x512@2x.png", pixels: 1024),
]

let menuBarSpecs: [MenuBarSpec] = [
    MenuBarSpec(filename: "MenuBarIcon.png", pixels: 18, marginPx: 1.0, blackPoint: 0.08, whitePoint: 0.76),
    MenuBarSpec(filename: "MenuBarIcon@2x.png", pixels: 36, marginPx: 2.0, blackPoint: 0.04, whitePoint: 0.86),
    MenuBarSpec(filename: "MenuBarIcon@3x.png", pixels: 54, marginPx: 3.0, blackPoint: 0.02, whitePoint: 0.92),
]

func fail(_ message: String) -> Never {
    fputs("error: \(message)\n", stderr)
    exit(1)
}

func resolveDefaultLogoPath() -> String {
    let fm = FileManager.default
    let scriptUrl = URL(fileURLWithPath: CommandLine.arguments[0]).standardizedFileURL
    let scriptDir = scriptUrl.deletingLastPathComponent()

    let candidates = [
        scriptDir.appendingPathComponent("../../../assets/logo.png").standardizedFileURL.path,
        scriptDir.appendingPathComponent("../../assets/logo.png").standardizedFileURL.path,
        URL(fileURLWithPath: fm.currentDirectoryPath).appendingPathComponent("assets/logo.png").standardizedFileURL.path,
    ]
    for path in candidates where fm.fileExists(atPath: path) {
        return path
    }
    return candidates[0]
}

func parseOptions(arguments: [String]) -> GeneratorOptions {
    var logoPath: String?
    var outPath: String?
    var menubarDir: String?
    var previewPath: String?
    var positional: [String] = []

    var i = 1
    while i < arguments.count {
        let arg = arguments[i]
        func nextValue(_ flag: String) -> String {
            guard i + 1 < arguments.count else {
                fail("Missing value for \(flag)")
            }
            i += 1
            return arguments[i]
        }

        if arg == "--logo" {
            logoPath = nextValue("--logo")
        } else if arg.hasPrefix("--logo=") {
            logoPath = String(arg.dropFirst("--logo=".count))
        } else if arg == "--out" || arg == "--iconset" {
            outPath = nextValue(arg)
        } else if arg.hasPrefix("--out=") {
            outPath = String(arg.dropFirst("--out=".count))
        } else if arg.hasPrefix("--iconset=") {
            outPath = String(arg.dropFirst("--iconset=".count))
        } else if arg == "--menubar-dir" {
            menubarDir = nextValue("--menubar-dir")
        } else if arg.hasPrefix("--menubar-dir=") {
            menubarDir = String(arg.dropFirst("--menubar-dir=".count))
        } else if arg == "--preview" {
            previewPath = nextValue("--preview")
        } else if arg.hasPrefix("--preview=") {
            previewPath = String(arg.dropFirst("--preview=".count))
        } else if arg == "-h" || arg == "--help" {
            fputs(
                "Usage: swift generate-icon.swift [--logo <assets/logo.png>] [--out <AppIcon.icns|dir>] [--menubar-dir <dir>] [--preview <png>]\n",
                stderr
            )
            exit(0)
        } else if arg.hasPrefix("-") {
            fail("Unknown option: \(arg)")
        } else {
            positional.append(arg)
        }
        i += 1
    }

    if outPath == nil, let firstPositional = positional.first {
        outPath = firstPositional
    }

    guard outPath != nil || menubarDir != nil || previewPath != nil else {
        fail("Specify at least one output: --out <path>, --menubar-dir <dir>, or --preview <path>")
    }

    return GeneratorOptions(
        logoPath: logoPath ?? resolveDefaultLogoPath(),
        outPath: outPath,
        menubarDir: menubarDir,
        previewPath: previewPath
    )
}

func loadAndExtractLogoMask(from path: String) -> ExtractedLogoMask {
    let url = URL(fileURLWithPath: path)
    guard FileManager.default.fileExists(atPath: path) else {
        fail("Logo file not found at \(path)")
    }
    guard let src = CGImageSourceCreateWithURL(url as CFURL, nil),
          let cgImg = CGImageSourceCreateImageAtIndex(src, 0, nil) else {
        fail("Failed to decode PNG image at \(path)")
    }

    let sw = cgImg.width
    let sh = cgImg.height
    guard sw > 0, sh > 0 else {
        fail("Logo image has invalid dimensions \(sw)x\(sh)")
    }

    let srgb = CGColorSpace(name: CGColorSpace.sRGB) ?? CGColorSpaceCreateDeviceRGB()
    var rgba = [UInt8](repeating: 0, count: sw * sh * 4)
    guard let ctx = CGContext(
        data: &rgba,
        width: sw,
        height: sh,
        bitsPerComponent: 8,
        bytesPerRow: sw * 4,
        space: srgb,
        bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
    ) else {
        fail("Failed to create bitmap context for logo extraction")
    }
    ctx.clear(CGRect(x: 0, y: 0, width: sw, height: sh))
    ctx.draw(cgImg, in: CGRect(x: 0, y: 0, width: sw, height: sh))

    // Detect whether corners are already transparent or opaque white background
    let cornerCoords = [(0, 0), (sw - 1, 0), (0, sh - 1), (sw - 1, sh - 1)]
    let hasTransparentBg = cornerCoords.allSatisfy { (cx, cy) in
        rgba[(cy * sw + cx) * 4 + 3] < 16
    }

    var fullAlpha = [UInt8](repeating: 0, count: sw * sh)
    var minX = sw
    var maxX = -1
    var minY = sh
    var maxY = -1
    var sumA = 0.0
    var sumAX = 0.0

    for y in 0..<sh {
        for x in 0..<sw {
            let idx = (y * sw + x) * 4
            let aVal: UInt8
            if hasTransparentBg {
                aVal = rgba[idx + 3]
            } else {
                let r = Double(rgba[idx])
                let g = Double(rgba[idx + 1])
                let b = Double(rgba[idx + 2])
                let lum = 0.299 * r + 0.587 * g + 0.114 * b
                aVal = UInt8(max(0, min(255, Int(round(255.0 - lum)))))
            }
            fullAlpha[y * sw + x] = aVal
            if aVal > 2 {
                if x < minX { minX = x }
                if x > maxX { maxX = x }
                if y < minY { minY = y }
                if y > maxY { maxY = y }
                let af = Double(aVal)
                sumA += af
                sumAX += af * Double(x)
            }
        }
    }

    guard maxX >= minX, maxY >= minY, sumA > 0 else {
        fail("Logo image appears completely blank: \(path)")
    }

    let cw = maxX - minX + 1
    let ch = maxY - minY + 1
    var cropped = [UInt8](repeating: 0, count: cw * ch)
    for y in 0..<ch {
        for x in 0..<cw {
            cropped[y * cw + x] = fullAlpha[(minY + y) * sw + (minX + x)]
        }
    }

    // Subtle optical horizontal compensation (half of centroid offset, clamped to +-2.5%)
    let bboxMidX = Double(minX + maxX) * 0.5
    let centroidX = sumAX / sumA
    let rawShift = (bboxMidX - centroidX) / Double(cw) * 0.45
    let clampedShift = max(-0.025, min(0.025, rawShift))

    return ExtractedLogoMask(
        width: cw,
        height: ch,
        alpha: cropped,
        opticalShiftXFraction: CGFloat(clampedShift)
    )
}

func makeTintedGlyphImage(
    mask: ExtractedLogoMask,
    red: UInt8,
    green: UInt8,
    blue: UInt8
) -> CGImage {
    let count = mask.width * mask.height
    var rgba = [UInt8](repeating: 0, count: count * 4)
    for i in 0..<count {
        let a = mask.alpha[i]
        if a > 0 {
            let o = i * 4
            rgba[o + 0] = red
            rgba[o + 1] = green
            rgba[o + 2] = blue
            rgba[o + 3] = a
        }
    }
    let data = Data(rgba)
    let srgb = CGColorSpace(name: CGColorSpace.sRGB) ?? CGColorSpaceCreateDeviceRGB()
    guard let provider = CGDataProvider(data: data as CFData),
          let img = CGImage(
              width: mask.width,
              height: mask.height,
              bitsPerComponent: 8,
              bitsPerPixel: 32,
              bytesPerRow: mask.width * 4,
              space: srgb,
              bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.last.rawValue),
              provider: provider,
              decode: nil,
              shouldInterpolate: true,
              intent: .defaultIntent
          ) else {
        fail("Failed to construct tinted glyph CGImage")
    }
    return img
}

func renderAppIcon(pixels: Int, whiteGlyph: CGImage, opticalShiftXFraction: CGFloat) -> CGImage {
    let size = CGFloat(pixels)
    let colorSpace = CGColorSpace(name: CGColorSpace.sRGB) ?? CGColorSpaceCreateDeviceRGB()
    let bitmapInfo = CGImageAlphaInfo.premultipliedLast.rawValue

    guard let ctx = CGContext(
        data: nil,
        width: pixels,
        height: pixels,
        bitsPerComponent: 8,
        bytesPerRow: pixels * 4,
        space: colorSpace,
        bitmapInfo: bitmapInfo
    ) else {
        fail("Failed to create CGContext for \(pixels)px AppIcon")
    }

    ctx.setAllowsAntialiasing(true)
    ctx.setShouldAntialias(true)
    ctx.interpolationQuality = .high
    ctx.clear(CGRect(x: 0, y: 0, width: size, height: size))

    // Standard macOS HIG rounded-square app icon geometry (~824/1024 centered)
    let inset = size * (100.0 / 1024.0)
    let tileRect = CGRect(x: inset, y: inset, width: size - 2 * inset, height: size - 2 * inset)
    let cornerRadius = tileRect.width * 0.225
    let tilePath = CGPath(roundedRect: tileRect, cornerWidth: cornerRadius, cornerHeight: cornerRadius, transform: nil)

    // Subtle elevation drop shadow matching macOS Dock & Finder icons
    ctx.saveGState()
    ctx.setShadow(
        offset: CGSize(width: 0, height: -size * 0.016),
        blur: size * 0.036,
        color: CGColor(red: 0, green: 0, blue: 0, alpha: 0.34)
    )
    ctx.addPath(tilePath)
    ctx.setFillColor(CGColor(red: 13.0 / 255.0, green: 15.0 / 255.0, blue: 20.0 / 255.0, alpha: 1.0))
    ctx.fillPath()
    ctx.restoreGState()

    // Refined dark slate/obsidian gradient (#181A20 -> #0D0F14) clipped to squircle
    ctx.saveGState()
    ctx.addPath(tilePath)
    ctx.clip()

    let bgColors = [
        CGColor(red: 28.0 / 255.0, green: 31.0 / 255.0, blue: 39.0 / 255.0, alpha: 1.0), // Subtle lifted top sheen
        CGColor(red: 24.0 / 255.0, green: 26.0 / 255.0, blue: 32.0 / 255.0, alpha: 1.0), // #181A20 slate
        CGColor(red: 13.0 / 255.0, green: 15.0 / 255.0, blue: 20.0 / 255.0, alpha: 1.0), // #0D0F14 obsidian
    ] as CFArray
    let locations: [CGFloat] = [0.0, 0.32, 1.0]
    if let grad = CGGradient(colorsSpace: colorSpace, colors: bgColors, locations: locations) {
        ctx.drawLinearGradient(
            grad,
            start: CGPoint(x: tileRect.midX, y: tileRect.maxY),
            end: CGPoint(x: tileRect.midX, y: tileRect.minY),
            options: []
        )
    }

    // Soft top-center ambient specular glow for subtle tactile finish
    let glowColors = [
        CGColor(red: 1.0, green: 1.0, blue: 1.0, alpha: 0.085),
        CGColor(red: 1.0, green: 1.0, blue: 1.0, alpha: 0.0),
    ] as CFArray
    if let radial = CGGradient(colorsSpace: colorSpace, colors: glowColors, locations: [0.0, 1.0]) {
        let glowCenter = CGPoint(x: tileRect.midX, y: tileRect.maxY - tileRect.height * 0.08)
        ctx.drawRadialGradient(
            radial,
            startCenter: glowCenter,
            startRadius: 0,
            endCenter: glowCenter,
            endRadius: tileRect.width * 0.62,
            options: []
        )
    }
    ctx.restoreGState()

    // Crisp hairline inner rim highlight
    let rimWidth = max(0.75, size * 0.0055)
    let rimInset = rimWidth * 0.6
    let rimRect = tileRect.insetBy(dx: rimInset, dy: rimInset)
    let rimPath = CGPath(
        roundedRect: rimRect,
        cornerWidth: max(1.0, cornerRadius - rimInset),
        cornerHeight: max(1.0, cornerRadius - rimInset),
        transform: nil
    )
    ctx.saveGState()
    ctx.addPath(rimPath)
    ctx.setStrokeColor(CGColor(red: 1.0, green: 1.0, blue: 1.0, alpha: 0.14))
    ctx.setLineWidth(rimWidth)
    ctx.strokePath()
    ctx.restoreGState()

    // Centered white Huma bird glyph with macOS HIG safe padding (~18.5% inside squircle)
    let safePaddingRatio: CGFloat = 0.185
    let innerBox = tileRect.insetBy(
        dx: tileRect.width * safePaddingRatio,
        dy: tileRect.height * safePaddingRatio
    )
    let gw = CGFloat(whiteGlyph.width)
    let gh = CGFloat(whiteGlyph.height)
    let scale = min(innerBox.width / gw, innerBox.height / gh)
    let drawW = gw * scale
    let drawH = gh * scale
    let opticalDx = drawW * opticalShiftXFraction
    let glyphRect = CGRect(
        x: innerBox.midX - drawW * 0.5 + opticalDx,
        y: innerBox.midY - drawH * 0.5,
        width: drawW,
        height: drawH
    )

    ctx.saveGState()
    ctx.addPath(tilePath)
    ctx.clip()
    if pixels >= 64 {
        ctx.setShadow(
            offset: CGSize(width: 0, height: -size * 0.008),
            blur: size * 0.022,
            color: CGColor(red: 0, green: 0, blue: 0, alpha: 0.42)
        )
    }
    ctx.draw(whiteGlyph, in: glyphRect)
    ctx.restoreGState()

    guard let image = ctx.makeImage() else {
        fail("Failed to finalize \(pixels)px AppIcon CGImage")
    }
    return image
}

func renderMenuBarIcon(
    spec: MenuBarSpec,
    blackGlyph: CGImage,
    opticalShiftXFraction: CGFloat
) -> CGImage {
    let pixels = spec.pixels
    let size = CGFloat(pixels)
    let colorSpace = CGColorSpace(name: CGColorSpace.sRGB) ?? CGColorSpaceCreateDeviceRGB()

    // Render black silhouette at exact target pixel dimensions with high-quality filtering
    var buf = [UInt8](repeating: 0, count: pixels * pixels * 4)
    guard let ctx = CGContext(
        data: &buf,
        width: pixels,
        height: pixels,
        bitsPerComponent: 8,
        bytesPerRow: pixels * 4,
        space: colorSpace,
        bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
    ) else {
        fail("Failed to create CGContext for \(spec.filename)")
    }

    ctx.setAllowsAntialiasing(true)
    ctx.setShouldAntialias(true)
    ctx.interpolationQuality = .high
    ctx.clear(CGRect(x: 0, y: 0, width: size, height: size))

    let avail = size - spec.marginPx * 2.0
    let gw = CGFloat(blackGlyph.width)
    let gh = CGFloat(blackGlyph.height)
    let scale = min(avail / gw, avail / gh)
    let drawW = gw * scale
    let drawH = gh * scale
    let opticalDx = drawW * opticalShiftXFraction
    let drawRect = CGRect(
        x: (size - drawW) * 0.5 + opticalDx,
        y: (size - drawH) * 0.5,
        width: drawW,
        height: drawH
    )
    ctx.draw(blackGlyph, in: drawRect)

    // Ensure pure black RGB=(0,0,0) with crisp contrast levels (clean edges, solid stroke cores)
    let span = max(0.01, spec.whitePoint - spec.blackPoint)
    var outBuf = [UInt8](repeating: 0, count: pixels * pixels * 4)
    for i in 0..<(pixels * pixels) {
        let rawA = buf[i * 4 + 3]
        if rawA > 0 {
            let norm = Double(rawA) / 255.0
            let leveled = max(0.0, min(1.0, (norm - spec.blackPoint) / span))
            let finalA = UInt8(max(0, min(255, Int(round(leveled * 255.0)))))
            if finalA > 0 {
                outBuf[i * 4 + 0] = 0
                outBuf[i * 4 + 1] = 0
                outBuf[i * 4 + 2] = 0
                outBuf[i * 4 + 3] = finalA
            }
        }
    }

    let data = Data(outBuf)
    guard let provider = CGDataProvider(data: data as CFData),
          let image = CGImage(
              width: pixels,
              height: pixels,
              bitsPerComponent: 8,
              bitsPerPixel: 32,
              bytesPerRow: pixels * 4,
              space: colorSpace,
              bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.last.rawValue),
              provider: provider,
              decode: nil,
              shouldInterpolate: true,
              intent: .defaultIntent
          ) else {
        fail("Failed to finalize \(spec.filename)")
    }
    return image
}

func writePng(_ image: CGImage, to url: URL) {
    guard let dest = CGImageDestinationCreateWithURL(
        url as CFURL,
        UTType.png.identifier as CFString,
        1,
        nil
    ) else {
        fail("Failed to create PNG destination at \(url.path)")
    }
    CGImageDestinationAddImage(dest, image, nil)
    guard CGImageDestinationFinalize(dest) else {
        fail("Failed to write PNG at \(url.path)")
    }
}

func runIconutil(iconsetDir: URL, outputIcns: URL) {
    let parent = outputIcns.deletingLastPathComponent()
    do {
        try FileManager.default.createDirectory(at: parent, withIntermediateDirectories: true)
    } catch {
        fail("Failed to create parent directory \(parent.path): \(error.localizedDescription)")
    }

    let proc = Process()
    proc.executableURL = URL(fileURLWithPath: "/usr/bin/iconutil")
    proc.arguments = ["-c", "icns", iconsetDir.path, "-o", outputIcns.path]
    let errPipe = Pipe()
    proc.standardError = errPipe
    do {
        try proc.run()
        let errData = errPipe.fileHandleForReading.readDataToEndOfFile()
        proc.waitUntilExit()
        if proc.terminationStatus != 0 {
            let errText = String(data: errData, encoding: .utf8) ?? ""
            fail("iconutil failed (exit \(proc.terminationStatus)): \(errText)")
        }
    } catch {
        fail("Failed to execute iconutil: \(error.localizedDescription)")
    }
}

func run() {
    let options = parseOptions(arguments: CommandLine.arguments)
    let mask = loadAndExtractLogoMask(from: options.logoPath)
    let whiteGlyph = makeTintedGlyphImage(mask: mask, red: 0xF7, green: 0xF9, blue: 0xFC)
    let blackGlyph = makeTintedGlyphImage(mask: mask, red: 0x00, green: 0x00, blue: 0x00)
    let fm = FileManager.default

    var rendered1024: CGImage?

    if let outPath = options.outPath {
        let outUrl = URL(fileURLWithPath: outPath)
        let isIcns = outUrl.pathExtension.lowercased() == "icns"

        let iconsetDir: URL
        var cleanupDir: URL?
        if isIcns {
            let tmpDir = URL(fileURLWithPath: NSTemporaryDirectory())
                .appendingPathComponent("huma-iconset-\(UUID().uuidString).iconset")
            iconsetDir = tmpDir
            cleanupDir = tmpDir
        } else {
            iconsetDir = outUrl
        }

        do {
            try fm.createDirectory(at: iconsetDir, withIntermediateDirectories: true)
        } catch {
            fail("Failed to create iconset directory \(iconsetDir.path): \(error.localizedDescription)")
        }

        defer {
            if let dir = cleanupDir {
                try? fm.removeItem(at: dir)
            }
        }

        for spec in appIconSpecs {
            let image = renderAppIcon(
                pixels: spec.pixels,
                whiteGlyph: whiteGlyph,
                opticalShiftXFraction: mask.opticalShiftXFraction
            )
            if spec.pixels == 1024 {
                rendered1024 = image
            }
            writePng(image, to: iconsetDir.appendingPathComponent(spec.filename))
        }

        if isIcns {
            runIconutil(iconsetDir: iconsetDir, outputIcns: outUrl)
        }
    }

    if let previewPath = options.previewPath {
        let previewUrl = URL(fileURLWithPath: previewPath)
        do {
            try fm.createDirectory(at: previewUrl.deletingLastPathComponent(), withIntermediateDirectories: true)
        } catch {
            fail("Failed to create preview directory: \(error.localizedDescription)")
        }
        let img = rendered1024 ?? renderAppIcon(
            pixels: 1024,
            whiteGlyph: whiteGlyph,
            opticalShiftXFraction: mask.opticalShiftXFraction
        )
        writePng(img, to: previewUrl)
    }

    if let menubarDir = options.menubarDir {
        let dirUrl = URL(fileURLWithPath: menubarDir)
        do {
            try fm.createDirectory(at: dirUrl, withIntermediateDirectories: true)
        } catch {
            fail("Failed to create menubar icon directory \(menubarDir): \(error.localizedDescription)")
        }
        for spec in menuBarSpecs {
            let img = renderMenuBarIcon(
                spec: spec,
                blackGlyph: blackGlyph,
                opticalShiftXFraction: mask.opticalShiftXFraction
            )
            writePng(img, to: dirUrl.appendingPathComponent(spec.filename))
        }
    }
}

run()
