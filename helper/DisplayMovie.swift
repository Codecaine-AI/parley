@preconcurrency import AVFoundation
import CoreImage

/// Only switched recordings need a new movie. Each part is one unpaused range of one
/// display. Keep source timestamps, extending the first frame back to mouse-down
/// during stream setup, so repeated switches never move the sound relative to the video.
struct DisplayMovie: Decodable {
  struct Part: Decodable {
    let path, fallback: String?
    let at, duration, from, delay: Int
    let rect: [Double]
  }
  let width, height: Int
  let parts: [Part]

  static func join(plan: URL, out: URL) async throws -> [String: Any] {
    let movie = try JSONDecoder().decode(Self.self, from: Data(contentsOf: plan))
    // Switching between Annotate and Dictate leaves clips of one display at one size. Copy
    // their samples: encoding a minute of video again takes longer than anything else at finish.
    do {
      if let copied = try await movie.copy(out) { return copied }
    } catch {
      FileHandle.standardError.write(Data("Display movie copy failed, encoding instead: \(error)\n".utf8))
    }
    try? FileManager.default.removeItem(at: out)
    return try await movie.write(out)
  }

  /// The parts one after the other, each compressed frame moved to its new time. Nil when that
  /// can't be exact: a part that needs scaling, has no movie, starts inside its clip (after a
  /// pause there, so between keyframes), that its clip does not cover, or whose clip has edits.
  /// No edit list: edits also carry the frames around a cut, which flash up at the switch.
  private func copy(_ out: URL) async throws -> [String: Any]? {
    guard let last = parts.last else { return nil }
    let end = last.at + last.duration
    func time(_ ms: Int) -> CMTime { CMTime(value: CMTimeValue(ms), timescale: 1000) }
    let slack = time(100), tick = CMTime(value: 1, timescale: 60_000)
    // Reordered frames are decoded before time zero. Without room there the writer moves the
    // whole picture later, away from the sound.
    let zero = time(1000)
    var clips: [(AVURLAsset, AVAssetTrack, CMTimeMapping)] = []
    var format: CMFormatDescription?
    for part in parts {
      guard let path = part.path, part.rect.count == 4, part.from == 0, part.duration > part.delay,
            zip(part.rect, [0, 0, 1, 1]).allSatisfy({ abs($0 - $1) < 0.000_1 }) else { return nil }
      let asset = AVURLAsset(url: URL(filePath: path), options: [AVURLAssetPreferPreciseDurationAndTimingKey: true])
      guard let track = try await asset.loadTracks(withMediaType: .video).first else { return nil }
      let (size, range, formats) = try await track.load(.naturalSize, .timeRange, .formatDescriptions)
      // Compressed frames ignore edits: a clip that hides its start or opens on a gap would show
      // the one and lose the other.
      let segments = try await track.load(.segments)
      guard segments.count == 1, let whole = segments.first, !whole.isEmpty,
            whole.timeMapping.source.duration == whole.timeMapping.target.duration else { return nil }
      // One decoder setup for the whole track: other settings would need a second one.
      guard size == CGSize(width: width, height: height), formats.count == 1,
            format.map({ Self.decoder($0) == Self.decoder(formats[0]) }) ?? true,
            range.start < slack, time(part.duration - part.delay) - range.end < slack else { return nil }
      format = formats[0]
      clips.append((asset, track, whole.timeMapping))
    }
    try? FileManager.default.removeItem(at: out)
    let writer = try AVAssetWriter(outputURL: out, fileType: .mp4)
    let input = AVAssetWriterInput(mediaType: .video, outputSettings: nil, sourceFormatHint: format)
    input.mediaTimeScale = 60_000
    // Every frame is at hand, so never make the reader wait for the writer's interleaving.
    input.expectsMediaDataInRealTime = true
    writer.add(input)
    guard writer.startWriting() else { throw HelperError(writer.error?.localizedDescription ?? "Cannot start copied movie") }
    writer.startSession(atSourceTime: zero)
    defer { if writer.status == .writing { writer.cancelWriting() } }
    var decoded = CMTime.negativeInfinity
    for (part, (asset, track, mapping)) in zip(parts, clips) {
      let reader = try AVAssetReader(asset: asset)
      let output = AVAssetReaderTrackOutput(track: track, outputSettings: nil)
      output.alwaysCopiesSampleData = false
      reader.add(output)
      let stop = time(part.duration - part.delay)
      reader.timeRange = CMTimeRange(start: .zero, end: stop + time(1000))
      guard reader.startReading() else { throw HelperError(reader.error?.localizedDescription ?? "Cannot read display clip") }
      defer { reader.cancelReading() }
      let shift = zero + time(part.at + part.delay)
      // Compressed frames come with the file's own times, which start after zero by as much as
      // its frames are reordered. The clip's clock starts at the first one, which its one
      // segment must open on.
      var origin = CMTime.invalid
      while let sample = output.copyNextSampleBuffer() {
        guard CMSampleBufferGetNumSamples(sample) > 0 else { continue }
        guard CMSampleBufferGetNumSamples(sample) == 1 else { return nil }
        let first = !origin.isValid
        if first {
          let notes = CMSampleBufferGetSampleAttachmentsArray(sample, createIfNecessary: false) as? [[CFString: Any]]
          let opens = CMSampleBufferGetPresentationTimeStamp(sample)
          guard notes?.first?[kCMSampleAttachmentKey_NotSync] as? Bool != true,
                notes?.first?[kCMSampleAttachmentKey_DoNotDisplay] as? Bool != true,
                CMTimeAbsoluteValue(opens - mapping.source.start) < time(1) else { return nil }
          origin = mapping.source.start - mapping.target.start
        }
        let shown = CMSampleBufferGetPresentationTimeStamp(sample) - origin
        // Frames come in decode order. Those after the first one past the end may need it, so
        // the last few go too and the frame before them stays up a little longer.
        if shown >= stop { break }
        // The stream opens after the switch: its first frame holds from the switch until then.
        let at = first ? zero + time(part.at) : shown + shift
        let stamp = CMSampleBufferGetDecodeTimeStamp(sample)
        let order = CMTimeMaximum((stamp.isValid ? stamp - origin : shown) + shift - (first ? time(part.delay) : .zero), decoded + tick)
        guard order <= at else { return nil }
        decoded = order
        var timing = CMSampleTimingInfo(duration: CMSampleBufferGetDuration(sample), presentationTimeStamp: at, decodeTimeStamp: order)
        var moved: CMSampleBuffer?
        guard CMSampleBufferCreateCopyWithNewTiming(allocator: nil, sampleBuffer: sample, sampleTimingEntryCount: 1,
                                                    sampleTimingArray: &timing, sampleBufferOut: &moved) == noErr, let moved else {
          throw HelperError("Cannot move display frame")
        }
        while !input.isReadyForMoreMediaData {
          guard writer.status == .writing else { throw HelperError(writer.error?.localizedDescription ?? "Copied movie stopped") }
          Thread.sleep(forTimeInterval: 0.000_5)
        }
        guard input.append(moved) else { throw HelperError(writer.error?.localizedDescription ?? "Cannot append copied frame") }
      }
      if reader.status == .failed { throw HelperError(reader.error?.localizedDescription ?? "Display clip failed") }
      guard origin.isValid else { return nil }
    }
    writer.endSession(atSourceTime: zero + time(end))
    input.markAsFinished()
    await writer.finishWriting()
    guard writer.status == .completed else { throw HelperError(writer.error?.localizedDescription ?? "Copied movie failed") }
    let written = try await AVURLAsset(url: out).load(.duration)
    guard abs(written.seconds - Double(end) / 1000) < 0.1 else { throw HelperError("Copied movie duration changed") }
    return ["durationMs": end, "copied": true]
  }

  /// The codec and its setup (avcC, hvcC). Two clips can differ in notes such as a bit rate.
  private static func decoder(_ format: CMFormatDescription) -> [AnyHashable] {
    let atoms = CMFormatDescriptionGetExtension(format, extensionKey: kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms) as? [String: Any]
    return [CMFormatDescriptionGetMediaSubType(format), (atoms?["avcC"] ?? atoms?["hvcC"]) as? Data]
  }

  private func write(_ out: URL) async throws -> [String: Any] {
    guard let last = parts.last, width > 0, height > 0 else { throw HelperError("No display video to keep") }
    let duration = last.at + last.duration
    let writer = try AVAssetWriter(outputURL: out, fileType: .mp4)
    let input = AVAssetWriterInput(mediaType: .video, outputSettings: [
      AVVideoCodecKey: AVVideoCodecType.h264, AVVideoWidthKey: width, AVVideoHeightKey: height,
      AVVideoCompressionPropertiesKey: [AVVideoMaxKeyFrameIntervalDurationKey: 2, AVVideoAllowFrameReorderingKey: false],
    ])
    input.mediaTimeScale = 60_000
    let adapter = AVAssetWriterInputPixelBufferAdaptor(assetWriterInput: input, sourcePixelBufferAttributes: [
      kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_32BGRA,
      kCVPixelBufferWidthKey as String: width, kCVPixelBufferHeightKey as String: height,
      kCVPixelBufferIOSurfacePropertiesKey as String: [:] as [String: Any],
    ])
    writer.add(input)
    guard writer.startWriting() else { throw HelperError(writer.error?.localizedDescription ?? "Cannot start display movie") }
    writer.startSession(atSourceTime: .zero)
    defer { if writer.status == .writing { writer.cancelWriting() } }
    let context = CIContext(options: [.cacheIntermediates: false])
    let canvas = CGRect(x: 0, y: 0, width: width, height: height)
    let black = CIImage(color: .black).cropped(to: canvas)
    func time(_ ms: Int) -> CMTime { CMTime(value: CMTimeValue(ms), timescale: 1000) }
    func append(_ image: CIImage, at t: CMTime) throws {
      while !input.isReadyForMoreMediaData {
        guard writer.status == .writing else { throw HelperError(writer.error?.localizedDescription ?? "Display writer stopped") }
        Thread.sleep(forTimeInterval: 0.002)
      }
      var buffer: CVPixelBuffer?
      guard let pool = adapter.pixelBufferPool,
            CVPixelBufferPoolCreatePixelBuffer(nil, pool, &buffer) == kCVReturnSuccess,
            let buffer else { throw HelperError("Cannot allocate display frame") }
      context.render(image, to: buffer, bounds: canvas, colorSpace: CGColorSpace(name: CGColorSpace.sRGB))
      guard adapter.append(buffer, withPresentationTime: t) else {
        throw HelperError(writer.error?.localizedDescription ?? "Cannot append display frame")
      }
    }

    for part in parts {
      guard part.rect.count == 4 else { throw HelperError("Missing display rectangle") }
      var first = true
      if let path = part.path {
        let asset = AVURLAsset(url: URL(filePath: path))
        if let track = try? await asset.loadTracks(withMediaType: .video).first {
          let reader = try AVAssetReader(asset: asset)
          let output = AVAssetReaderTrackOutput(track: track, outputSettings: [
            kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_32BGRA,
          ])
          output.alwaysCopiesSampleData = false
          reader.add(output)
          let range = CMTimeRange(start: time(part.from), duration: time(part.duration - part.delay))
          reader.timeRange = range
          guard reader.startReading() else { throw HelperError(reader.error?.localizedDescription ?? "Cannot read display clip") }
          while let sample = output.copyNextSampleBuffer() {
            let pts = CMSampleBufferGetPresentationTimeStamp(sample)
            guard pts >= range.start, pts < range.end, let pixels = CMSampleBufferGetImageBuffer(sample) else { continue }
            let t = first ? time(part.at) : time(part.at + part.delay) + (pts - range.start)
            try autoreleasepool {
              let image = CIImage(cvPixelBuffer: pixels)
              let r = part.rect
              let fit = CGAffineTransform(a: r[2] * canvas.width / image.extent.width, b: 0, c: 0,
                                          d: r[3] * canvas.height / image.extent.height,
                                          tx: r[0] * canvas.width, ty: r[1] * canvas.height)
              try append(image.transformed(by: fit).composited(over: black), at: t)
            }
            first = false
          }
          if reader.status == .failed { throw HelperError(reader.error?.localizedDescription ?? "Display clip failed") }
        }
      }
      // A very short visit may have a screenshot but no movie samples yet.
      // Never carry an image from a different display or a pause across the cut.
      if first {
        let still = part.fallback.flatMap { CIImage(contentsOf: URL(filePath: $0)) }
        let image = still.map { $0.transformed(by: CGAffineTransform(
          scaleX: canvas.width / $0.extent.width, y: canvas.height / $0.extent.height)) }
        try append(image ?? black, at: time(part.at))
      }
    }
    writer.endSession(atSourceTime: time(duration))
    input.markAsFinished()
    await writer.finishWriting()
    guard writer.status == .completed else { throw HelperError(writer.error?.localizedDescription ?? "Display movie failed") }
    let written = try await AVURLAsset(url: out).load(.duration)
    guard abs(written.seconds - Double(duration) / 1000) < 0.1 else { throw HelperError("Display movie duration changed") }
    return ["durationMs": duration]
  }
}
