import CoreGraphics
import Foundation
import ImageIO
import UniformTypeIdentifiers

// Generates a crisp, minimal macOS AppIcon.iconset programmatically using CoreGraphics.
// Usage: swift generate-icon.swift <output-iconset-dir>

guard CommandLine.arguments.count >= 2 else {
    fputs("Usage: swift generate-icon.swift <output-iconset-dir>\n", stderr)
    exit(1)
}

let iconsetDir = CommandLine.arguments[1]
let fm = FileManager.default
try fm.createDirectory(atPath: iconsetDir, withIntermediateDirectories: true)

struct IconSpec {
    let filename: String
    let pixels: Int
}

let specs: [IconSpec] = [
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

func renderIcon(pixels: Int) -> CGImage? {
    let size = CGFloat(pixels)
    let colorSpace = CGColorSpaceCreateDeviceRGB()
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
        return nil
    }

    ctx.setAllowsAntialiasing(true)
    ctx.setShouldAntialias(true)
    ctx.interpolationQuality = .high

    // Clear transparent canvas
    ctx.clear(CGRect(x: 0, y: 0, width: size, height: size))

    // Standard macOS rounded-square app icon geometry (~824/1024 centered)
    let inset = size * (100.0 / 1024.0)
    let tileRect = CGRect(x: inset, y: inset, width: size - 2 * inset, height: size - 2 * inset)
    let cornerRadius = tileRect.width * 0.225
    let tilePath = CGPath(roundedRect: tileRect, cornerWidth: cornerRadius, cornerHeight: cornerRadius, transform: nil)

    // Subtle outer elevation shadow
    ctx.saveGState()
    ctx.setShadow(
        offset: CGSize(width: 0, height: -size * 0.018),
        blur: size * 0.042,
        color: CGColor(red: 0, green: 0, blue: 0, alpha: 0.36)
    )
    ctx.addPath(tilePath)
    ctx.setFillColor(CGColor(red: 0.07, green: 0.09, blue: 0.13, alpha: 1.0))
    ctx.fillPath()
    ctx.restoreGState()

    // Clip to rounded square for rich dark obsidian gradient
    ctx.saveGState()
    ctx.addPath(tilePath)
    ctx.clip()

    let bgColors = [
        CGColor(red: 0.145, green: 0.175, blue: 0.235, alpha: 1.0), // Top slate
        CGColor(red: 0.075, green: 0.095, blue: 0.135, alpha: 1.0), // Mid obsidian
        CGColor(red: 0.045, green: 0.055, blue: 0.085, alpha: 1.0), // Bottom deep charcoal
    ] as CFArray
    let locations: [CGFloat] = [0.0, 0.55, 1.0]
    if let grad = CGGradient(colorsSpace: colorSpace, colors: bgColors, locations: locations) {
        ctx.drawLinearGradient(
            grad,
            start: CGPoint(x: size * 0.5, y: tileRect.maxY),
            end: CGPoint(x: size * 0.5, y: tileRect.minY),
            options: []
        )
    }

    // Soft top-center ambient sheen for depth
    let glowColors = [
        CGColor(red: 0.45, green: 0.65, blue: 1.0, alpha: 0.16),
        CGColor(red: 0.45, green: 0.65, blue: 1.0, alpha: 0.0),
    ] as CFArray
    if let radial = CGGradient(colorsSpace: colorSpace, colors: glowColors, locations: [0.0, 1.0]) {
        let glowCenter = CGPoint(x: tileRect.midX, y: tileRect.maxY - tileRect.height * 0.12)
        ctx.drawRadialGradient(
            radial,
            startCenter: glowCenter,
            startRadius: 0,
            endCenter: glowCenter,
            endRadius: tileRect.width * 0.65,
            options: []
        )
    }
    ctx.restoreGState()

    // Crisp hairline inner rim highlight
    let rimInset = max(0.75, size * 0.004)
    let rimRect = tileRect.insetBy(dx: rimInset, dy: rimInset)
    let rimPath = CGPath(
        roundedRect: rimRect,
        cornerWidth: max(1.0, cornerRadius - rimInset),
        cornerHeight: max(1.0, cornerRadius - rimInset),
        transform: nil
    )
    ctx.saveGState()
    ctx.addPath(rimPath)
    ctx.setStrokeColor(CGColor(red: 1.0, green: 1.0, blue: 1.0, alpha: 0.16))
    ctx.setLineWidth(max(1.0, size * 0.008))
    ctx.strokePath()
    ctx.restoreGState()

    // Geometric Huma / Git-Branch Emblem (crisp white "H" formed by main trunk + merged branch)
    let w = tileRect.width
    let x0 = tileRect.minX
    let y0 = tileRect.minY

    let leftX = x0 + w * 0.34
    let rightX = x0 + w * 0.66
    let topY = y0 + w * 0.72
    let botY = y0 + w * 0.28
    let midY = y0 + w * 0.50

    let strokeW = max(1.6, w * 0.088)
    let nodeRadius = max(1.9, w * 0.095)
    let white = CGColor(red: 0.97, green: 0.98, blue: 1.0, alpha: 1.0)
    let darkFill = CGColor(red: 0.07, green: 0.09, blue: 0.13, alpha: 1.0)
    let accentCyan = CGColor(red: 0.42, green: 0.85, blue: 1.0, alpha: 1.0)

    ctx.saveGState()
    ctx.setLineCap(.round)
    ctx.setLineJoin(.round)
    ctx.setStrokeColor(white)
    ctx.setLineWidth(strokeW)

    // Left main Git trunk
    ctx.beginPath()
    ctx.move(to: CGPoint(x: leftX, y: botY))
    ctx.addLine(to: CGPoint(x: leftX, y: topY))
    ctx.strokePath()

    // Right branch trunk
    ctx.beginPath()
    ctx.move(to: CGPoint(x: rightX, y: botY))
    ctx.addLine(to: CGPoint(x: rightX, y: topY))
    ctx.strokePath()

    // Smooth Git branch bridge connecting left trunk -> right branch (forms geometric H)
    ctx.beginPath()
    ctx.move(to: CGPoint(x: leftX, y: botY + w * 0.10))
    ctx.addCurve(
        to: CGPoint(x: rightX, y: midY + w * 0.04),
        control1: CGPoint(x: leftX, y: midY + w * 0.04),
        control2: CGPoint(x: rightX - w * 0.06, y: midY + w * 0.04)
    )
    ctx.strokePath()
    ctx.restoreGState()

    // Commit nodes: hollow crisp white rings on left top, left bottom, right bottom; glowing cyan-white node on right top (active head)
    let nodes: [(CGPoint, Bool)] = [
        (CGPoint(x: leftX, y: topY), false),
        (CGPoint(x: leftX, y: botY), false),
        (CGPoint(x: rightX, y: botY), false),
        (CGPoint(x: rightX, y: topY), true),
    ]

    for (pt, isHead) in nodes {
        let outerRect = CGRect(
            x: pt.x - nodeRadius,
            y: pt.y - nodeRadius,
            width: nodeRadius * 2,
            height: nodeRadius * 2
        )
        ctx.saveGState()
        ctx.setFillColor(isHead ? accentCyan : white)
        ctx.fillEllipse(in: outerRect)

        if pixels >= 32 {
            let innerRadius = nodeRadius * (isHead ? 0.36 : 0.44)
            let innerRect = CGRect(
                x: pt.x - innerRadius,
                y: pt.y - innerRadius,
                width: innerRadius * 2,
                height: innerRadius * 2
            )
            ctx.setFillColor(isHead ? white : darkFill)
            ctx.fillEllipse(in: innerRect)
        }
        ctx.restoreGState()
    }

    return ctx.makeImage()
}

for spec in specs {
    guard let image = renderIcon(pixels: spec.pixels) else {
        fputs("Failed to render \(spec.filename)\n", stderr)
        exit(1)
    }
    let outUrl = URL(fileURLWithPath: iconsetDir).appendingPathComponent(spec.filename)
    guard let dest = CGImageDestinationCreateWithURL(
        outUrl as CFURL,
        UTType.png.identifier as CFString,
        1,
        nil
    ) else {
        fputs("Failed to create PNG destination for \(spec.filename)\n", stderr)
        exit(1)
    }
    CGImageDestinationAddImage(dest, image, nil)
    guard CGImageDestinationFinalize(dest) else {
        fputs("Failed to finalize PNG for \(spec.filename)\n", stderr)
        exit(1)
    }
}
