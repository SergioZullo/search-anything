// Writes synthetic documents with known content (ground truth for evals):
// a 3-page text PDF (one topic per page), an image-only "scanned" PDF, and txt/md/rtf/docx notes.
//   swift make_docs.swift <out_dir>
import AppKit

let out = URL(fileURLWithPath: CommandLine.arguments[1])
try? FileManager.default.createDirectory(at: out, withIntermediateDirectories: true)

func pdf(_ name: String, pages: [(CGContext, CGRect) -> Void]) {
    var box = CGRect(x: 0, y: 0, width: 612, height: 792)
    let ctx = CGContext(out.appendingPathComponent(name) as CFURL, mediaBox: &box, nil)!
    for draw in pages {
        ctx.beginPDFPage(nil)
        NSGraphicsContext.saveGraphicsState()
        NSGraphicsContext.current = NSGraphicsContext(cgContext: ctx, flipped: false)
        draw(ctx, box)
        NSGraphicsContext.restoreGraphicsState()
        ctx.endPDFPage()
    }
    ctx.closePDF()
}

func text(_ s: String, in r: CGRect, size: CGFloat = 13, bold: Bool = false) {
    let style = NSMutableParagraphStyle(); style.lineSpacing = 4
    (s as NSString).draw(in: r, withAttributes: [.font: bold ? NSFont.boldSystemFont(ofSize: size) : NSFont.systemFont(ofSize: size),
                                                 .paragraphStyle: style])
}

let body = CGRect(x: 60, y: 60, width: 492, height: 620)
pdf("Annual notes 2026.pdf", pages: [
    { _, _ in text("Quarterly business review", in: CGRect(x: 60, y: 700, width: 492, height: 40), size: 22, bold: true)
              text("Revenue grew 20% compared to last year, driven by strong sales in Europe and a new enterprise plan. Operating costs stayed flat, and the team hired four engineers. Next quarter we will focus on retention and on expanding the partner program in Japan.", in: body) },
    { _, _ in text("Hiking trip to Mount Fuji", in: CGRect(x: 60, y: 700, width: 492, height: 40), size: 22, bold: true)
              text("We started the climb from the Yoshida trail at the fifth station before sunrise. The path was rocky and cold near the summit, but the view of the clouds below the crater was unforgettable. Pack warm gloves, a headlamp and enough water; the mountain huts sell instant noodles.", in: body) },
    { _, _ in text("Sourdough bread recipe", in: CGRect(x: 60, y: 700, width: 492, height: 40), size: 22, bold: true)
              text("Feed the starter the night before. Mix 500 g flour, 350 g water and 100 g active starter, rest for an hour, then add 10 g salt. Stretch and fold four times, shape a boule, proof overnight in the fridge and bake in a Dutch oven at 250 °C.", in: body) },
])

// "Scanned" receipt: text rendered into an image, so the PDF has no text layer.
let receipt = NSImage(size: NSSize(width: 900, height: 1200))
receipt.lockFocus()
NSColor(white: 0.97, alpha: 1).setFill(); NSRect(x: 0, y: 0, width: 900, height: 1200).fill()
let lines = ["BLUE BOTTLE COFFEE", "Hayes Valley, San Francisco", "", "Oat latte            5.50", "Almond croissant     4.75",
             "Cold brew            4.25", "", "TOTAL               14.50", "VISA **** 4242", "Thank you for visiting!"]
for (i, l) in lines.enumerated() {
    (l as NSString).draw(at: NSPoint(x: 120, y: 1050 - i * 60), withAttributes: [.font: NSFont.monospacedSystemFont(ofSize: 34, weight: i == 0 ? .bold : .regular)])
}
receipt.unlockFocus()
let receiptCG = receipt.cgImage(forProposedRect: nil, context: nil, hints: nil)!
pdf("Scan 2026-09-14.pdf", pages: [{ ctx, box in ctx.draw(receiptCG, in: box.insetBy(dx: 40, dy: 40)) }])

/// Sections of about a chunk each. "kiln" is everywhere in the first ones, "glaze" only in the middle one, "schedule" only
/// in the last: no chunk holds more than two of the three words.
let potteryHandbook: String = {
    let kilnSections = [
        "Loading the electric kiln. Stack the shelves on their posts with a finger's width between every pot and the elements, "
        + "and keep the top shelf a hand below the lid. Bisque ware may touch; nothing wet may go in. Brush a thin coat of kiln wash "
        + "on every shelf, let it dry, and never fire a shelf that is cracked. A kiln packed too tight fires unevenly, so leave "
        + "gaps for the heat to travel and put the tallest pots near the middle where the kiln runs hottest.",
        "Kiln safety. The kiln room needs a window or a vent that is open whenever the kiln is hot, because the first hours of a "
        + "firing give off fumes. Keep the floor around the kiln clear of cardboard, rags and bags of clay, and wear the long "
        + "gloves when you open the lid. The outside of the kiln stays hot for hours after the switch is off, so hang the sign on "
        + "the door and do not lean on the kiln or hang wet towels on it.",
        "Kiln elements and sitters. The coils in the walls of the kiln wear thin with use and are changed when the kiln no longer "
        + "reaches its top heat in the usual time. The kiln sitter holds a small cone that bends and shuts the kiln off, and "
        + "the sitter is checked before each firing: the claw must move freely and the cone must sit level on its rods. A kiln "
        + "that keeps firing past its cone is a fire risk, so report a stuck sitter at once.",
        "Unloading the kiln. Wait until the kiln has cooled to the touch before opening it wide; opening early can crack pots with "
        + "a loud ping. Lift each piece out with both hands, scrape drips off the shelves with the chisel and put the shelves "
        + "back on the rack. Write the date on the log sheet next to the kiln, note any pot that stuck or cracked, and leave the "
        + "kiln lid propped open an inch so that damp air can leave.",
    ]
    let glazeSection = "Mixing and brushing. Stir the bucket well before use, because the heavy minerals sink to the bottom overnight. "
        + "Dip tall pots with tongs for three seconds and wipe the foot clean with a damp sponge so that nothing sticks to the shelf. "
        + "Brushed coats go on in three even layers, each left to dry. Glaze that has gone thin is thickened by letting it settle "
        + "and pouring off the clear water on top; glaze that has gone thick gets a little water and a long stir."
    let scheduleSection = "Booking and fees. The weekly rota is pinned beside the sink: members book a bench for a morning or an "
        + "afternoon, and the studio manager draws up the schedule on Friday for the week ahead. Cancel at least a day before, "
        + "or the slot is lost and the fee is not refunded. Monthly members get two guest passes, and the open evening is the "
        + "first Thursday of each month."
    let filler = "Throwing basics. Wedge the clay until no air is left, centre it on the wheel with firm steady pressure and open "
        + "it with your thumbs. Pull the walls up in three slow passes, keeping your hands wet and your elbows braced against "
        + "your thighs. Cut the pot from the wheel with a wire and set it on a board to stiffen overnight under a loose sheet."
    return (kilnSections + [filler, glazeSection, filler, scheduleSection]).joined(separator: "\n\n")
}()

let notes: [(String, String)] = [
    ("Groceries.txt", "Grocery list for the weekend: milk, eggs, bread, apples, coffee beans and dish soap."),
    ("Tokyo itinerary.md", "# Tokyo trip\n\nFlight to Tokyo Haneda on November 14. Hotel in Shinjuku for five nights. Day trip to Kamakura on Sunday to see the Great Buddha."),
    ("Meeting notes.rtf", "Design review moved to Thursday at 3pm because Sam was sick. Priya will update the calendar invite and Sam will share the onboarding mockups."),
    ("Vector search notes.docx", "Notes on implementing cosine similarity search over embedding vectors with Accelerate in Swift: normalize vectors, use cblas_sgemv, keep the top-k with a heap."),
    // The short note says the three words of "kiln glaze schedule" together, in one chunk (evals/docs-phrase.json).
    ("Studio memo.txt", "Studio memo, week 12. Parking: the side gate is locked after eight, ring Dana for the key. Invoices: send the clay order to accounts by Wednesday and keep the receipt for the van hire. Open evening: put out twelve chairs and the donation jar, and ask Priya to bring the biscuits. Kiln glaze schedule: bisque fire to cone 04, then glaze fire to cone 6 with a slow cool. Newsletter: Sam is collecting photos of finished bowls for the spring issue, send yours by the 20th. Lost property: one green apron and a pair of safety glasses are in the box by the door."),
    // The long handbook holds the same three words, scattered over its sections and never within one chunk of each other,
    // and is as close in meaning to "kiln" as a text can be.
    ("Pottery studio handbook.md", potteryHandbook),
]
for (name, content) in notes {
    let url = out.appendingPathComponent(name)
    switch url.pathExtension {
    case "rtf", "docx":
        let attr = NSAttributedString(string: content, attributes: [.font: NSFont.systemFont(ofSize: 13)])
        let type: NSAttributedString.DocumentType = url.pathExtension == "rtf" ? .rtf : .officeOpenXML
        let data = try! attr.data(from: NSRange(location: 0, length: attr.length), documentAttributes: [.documentType: type])
        try! data.write(to: url)
    default:
        try! content.write(to: url, atomically: true, encoding: .utf8)
    }
}
print("ok")
