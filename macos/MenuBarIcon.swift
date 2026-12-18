import AppKit

@MainActor
enum MenuBarIcon {
    static let offline = make(opacity: 0.55)
    static let listening = make()
    static let active = make(filled: true)

    // Adapted from Lucide refresh-cw and wifi-low. See AppIcon.svg for the ISC license.
    // Draw in points so AppKit can rasterize at the menu bar display's scale.
    private static func make(opacity: CGFloat = 1, filled: Bool = false) -> NSImage {
        let image = NSImage(size: NSSize(width: 18, height: 18), flipped: true) { _ in
            guard let context = NSGraphicsContext.current?.cgContext else { return false }
            context.setLineCap(.round)
            context.setLineJoin(.round)
            context.setStrokeColor(gray: 0, alpha: opacity)
            context.setFillColor(gray: 0, alpha: opacity)
            context.translateBy(x: 9, y: 9)

            context.setLineWidth(1.4)
            for _ in 0..<2 {
                context.move(to: CGPoint(x: -7.5, y: 0))
                context.addCurve(to: CGPoint(x: 0, y: -7.5),
                                 control1: CGPoint(x: -7.5, y: -4.14), control2: CGPoint(x: -4.14, y: -7.5))
                context.addQuadCurve(to: CGPoint(x: 7.5, y: -3.5), control: CGPoint(x: 4.4, y: -7.5))
                context.addLines(between: [CGPoint(x: 7.5, y: -7), CGPoint(x: 7.5, y: -3.5), CGPoint(x: 4, y: -3.5)])
                context.rotate(by: .pi)
            }
            context.strokePath()

            context.setLineWidth(1.7)
            context.move(to: CGPoint(x: -3.15, y: -0.4))
            context.addQuadCurve(to: CGPoint(x: 3.15, y: -0.4), control: CGPoint(x: 0, y: -3.1))
            if filled {
                context.addLine(to: CGPoint(x: 0, y: 2.8))
                context.closePath()
                context.drawPath(using: .fillStroke)
            } else {
                context.strokePath()
                context.fillEllipse(in: CGRect(x: -1.25, y: 1.4, width: 2.5, height: 2.5))
            }
            return true
        }
        image.isTemplate = true
        return image
    }
}
