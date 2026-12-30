import Foundation

/// The `message_id` that the turn for one iMessage carries. The daemon takes a
/// UUID and answers a second request with the same id by returning the first
/// turn, so the id must be the same on every try and for every start of the
/// bridge: it comes from the iMessage guid that the ledger claims, never from
/// chance. Two 64-bit FNV-1a runs with different seeds fill the 16 bytes; the
/// version and variant bits make it a well-formed UUID.
func turnMessageID(forMessage messageID: String) -> String {
    func fnv1a(_ seed: UInt64, _ bytes: [UInt8]) -> UInt64 {
        var hash = seed
        for byte in bytes {
            hash ^= UInt64(byte)
            hash = hash &* 0x0000_0100_0000_01B3
        }
        return hash
    }
    let bytes = Array("ocean-imessage:turn:\(messageID)".utf8)
    let high = fnv1a(0xCBF2_9CE4_8422_2325, bytes)
    let low = fnv1a(0x84222325_CBF29CE4, bytes.reversed())
    var raw = [UInt8](repeating: 0, count: 16)
    for index in 0..<8 {
        raw[index] = UInt8(truncatingIfNeeded: high >> UInt64(56 - 8 * index))
        raw[8 + index] = UInt8(truncatingIfNeeded: low >> UInt64(56 - 8 * index))
    }
    raw[6] = (raw[6] & 0x0F) | 0x50
    raw[8] = (raw[8] & 0x3F) | 0x80
    return UUID(uuid: (
        raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
        raw[8], raw[9], raw[10], raw[11], raw[12], raw[13], raw[14], raw[15]
    )).uuidString.lowercased()
}
