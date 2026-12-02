#!/usr/bin/env swift
// Generates AppIcon.icns from a programmatic design.
// Usage: swift make-icon.swift  (run from the gui/ dir)
//
// Design: Paddock mark — dark squircle with a chartreuse fenced square (open
// gate) and a single dot. Same geometry as docs/brand/paddock-icon.svg.

import AppKit
import Foundation

let here = URL(fileURLWithPath: FileManager.default.currentDirectoryPath)
let iconset = here.appendingPathComponent("AppIcon.iconset")
try? FileManager.default.removeItem(at: iconset)
try FileManager.default.createDirectory(at: iconset, withIntermediateDirectories: true)

let sizes: [(String, Int)] = [
    ("icon_16x16", 16), ("icon_16x16@2x", 32),
    ("icon_32x32", 32), ("icon_32x32@2x", 64),
    ("icon_128x128", 128), ("icon_128x128@2x", 256),
    ("icon_256x256", 256), ("icon_256x256@2x", 512),
    ("icon_512x512", 512), ("icon_512x512@2x", 1024),
]

// Paddock mark: a fenced rounded square with an open gate and a single dot.
// Geometry mirrors docs/brand/paddock-icon.svg (1024 canvas) one-for-one; scale
// factor px/1024. Palette matches app/src/style.css (--bg, --accent).
func rgb(_ hex: UInt32, _ a: CGFloat = 1) -> CGColor {
    CGColor(srgbRed: CGFloat((hex >> 16) & 255) / 255, green: CGFloat((hex >> 8) & 255) / 255,
            blue: CGFloat(hex & 255) / 255, alpha: a)
}

func makePNG(size px: Int) -> Data? {
    let pf = CGFloat(px)
    guard let rep = NSBitmapImageRep(
        bitmapDataPlanes: nil, pixelsWide: px, pixelsHigh: px,
        bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
        colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 32)
    else { return nil }
    rep.size = NSSize(width: pf, height: pf)

    NSGraphicsContext.saveGraphicsState()
    defer { NSGraphicsContext.restoreGraphicsState() }
    guard let nsctx = NSGraphicsContext(bitmapImageRep: rep) else { return nil }
    NSGraphicsContext.current = nsctx
    let ctx = nsctx.cgContext
    let s = pf / 1024
    let cs = CGColorSpace(name: CGColorSpace.sRGB)!

    let body = CGRect(x: 100 * s, y: 100 * s, width: 824 * s, height: 824 * s)
    let squircle = CGPath(roundedRect: body, cornerWidth: 184 * s, cornerHeight: 184 * s, transform: nil)

    // Soft drop shadow (drawn first, in bottom-up device space).
    ctx.saveGState()
    ctx.setShadow(offset: CGSize(width: 0, height: -14 * s), blur: 28 * s, color: rgb(0x000000, 0.45))
    ctx.setFillColor(rgb(0x000000))
    ctx.addPath(squircle); ctx.fillPath()
    ctx.restoreGState()

    // Dark base: vertical gradient, top (y high in bottom-up space) is lighter.
    ctx.saveGState()
    ctx.addPath(squircle); ctx.clip()
    let bg = CGGradient(colorsSpace: cs, colors: [rgb(0x151922), rgb(0x090A0E)] as CFArray, locations: [0, 1])!
    ctx.drawLinearGradient(bg, start: CGPoint(x: 0, y: body.maxY), end: CGPoint(x: 0, y: body.minY), options: [])
    let hl = CGGradient(colorsSpace: cs, colors: [rgb(0xFFFFFF, 0.07), rgb(0xFFFFFF, 0)] as CFArray, locations: [0, 1])!
    ctx.drawLinearGradient(hl, start: CGPoint(x: 0, y: body.maxY),
                           end: CGPoint(x: 0, y: body.maxY - 0.4 * body.height), options: [])
    ctx.restoreGState()

    // Hairline inner border.
    ctx.setStrokeColor(rgb(0xFFFFFF, 0.09)); ctx.setLineWidth(2 * s)
    ctx.addPath(CGPath(roundedRect: body.insetBy(dx: 1 * s, dy: 1 * s),
                       cornerWidth: 183 * s, cornerHeight: 183 * s, transform: nil))
    ctx.strokePath()

    // Switch to SVG space (y down) for the mark.
    ctx.translateBy(x: 0, y: pf); ctx.scaleBy(x: s, y: -s)
    let accent = CGGradient(colorsSpace: cs, colors: [rgb(0xD4F66F), rgb(0xB3DD40)] as CFArray, locations: [0, 1])!
    // Gradient spans the shape's own bbox (SVG objectBoundingBox): y0...y1.
    func drawAccent(_ y0: CGFloat, _ y1: CGFloat, _ fill: () -> Void, stroked: Bool) {
        ctx.saveGState()
        fill()
        if stroked { ctx.replacePathWithStrokedPath() }
        ctx.clip()
        ctx.drawLinearGradient(accent, start: CGPoint(x: 0, y: y0), end: CGPoint(x: 0, y: y1),
                               options: [.drawsBeforeStartLocation, .drawsAfterEndLocation])
        ctx.restoreGState()
    }
    // Fence with the gate gap at the bottom: M590 752 H632 A120 .. 392 752 H434
    drawAccent(272, 752, {
        ctx.setLineWidth(72); ctx.setLineCap(.round); ctx.setLineJoin(.round)
        ctx.move(to: CGPoint(x: 590, y: 752))
        ctx.addArc(tangent1End: CGPoint(x: 752, y: 752), tangent2End: CGPoint(x: 752, y: 392), radius: 120)
        ctx.addArc(tangent1End: CGPoint(x: 752, y: 272), tangent2End: CGPoint(x: 272, y: 272), radius: 120)
        ctx.addArc(tangent1End: CGPoint(x: 272, y: 272), tangent2End: CGPoint(x: 272, y: 752), radius: 120)
        ctx.addArc(tangent1End: CGPoint(x: 272, y: 752), tangent2End: CGPoint(x: 434, y: 752), radius: 120)
        ctx.addLine(to: CGPoint(x: 434, y: 752))
    }, stroked: true)
    drawAccent(430, 570, { ctx.addEllipse(in: CGRect(x: 512 - 70, y: 500 - 70, width: 140, height: 140)) }, stroked: false)

    return rep.representation(using: .png, properties: [:])
}

for (name, px) in sizes {
    guard let data = makePNG(size: px) else { continue }
    try data.write(to: iconset.appendingPathComponent("\(name).png"))
}

let proc = Process()
proc.executableURL = URL(fileURLWithPath: "/usr/bin/iconutil")
proc.arguments = ["-c", "icns", iconset.path, "-o", here.appendingPathComponent("AppIcon.icns").path]
try proc.run()
proc.waitUntilExit()
print("Wrote AppIcon.icns")
