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

  /// The parts one after the other with no sample encoded again. Nil when a part needs scaling,
  /// has no movie, or its clip does not cover it.
  private func copy(_ out: URL) async throws -> [String: Any]? {
    guard let last = parts.last else { return nil }
    let duration = last.at + last.duration
    func time(_ ms: Int) -> CMTime { CMTime(value: CMTimeValue(ms), timescale: 1000) }
    let slack = time(100)
    let composition = AVMutableComposition()
    guard let slot = composition.addMutableTrack(withMediaType: .video, preferredTrackID: kCMPersistentTrackID_Invalid) else { return nil }
    var codec: FourCharCode?
    for part in parts {
      guard let path = part.path, part.rect.count == 4,
            zip(part.rect, [0, 0, 1, 1]).allSatisfy({ abs($0 - $1) < 0.000_1 }) else { return nil }
      let asset = AVURLAsset(url: URL(filePath: path), options: [AVURLAssetPreferPreciseDurationAndTimingKey: true])
      guard let track = try await asset.loadTracks(withMediaType: .video).first else { return nil }
      let (size, range, formats) = try await track.load(.naturalSize, .timeRange, .formatDescriptions)
      guard size == CGSize(width: width, height: height), formats.count == 1 else { return nil }
      let kind = CMFormatDescriptionGetMediaSubType(formats[0])
      guard codec == nil || codec == kind else { return nil }
      codec = kind
      let wanted = CMTimeRange(start: time(part.from), duration: time(part.duration - part.delay))
      let found = wanted.intersection(range)
      guard found.duration > .zero, found.start - wanted.start < slack, wanted.end - found.end < slack else { return nil }
      // The stream opens after the switch. Hold its first frame until then, at normal speed:
      // a stretched edit would shift the picture in players that ignore edit rates.
      let start = time(part.at + part.delay) + (found.start - wanted.start)
      var at = time(part.at)
      if at < start {
        guard let first = track.makeSampleCursor(presentationTimeStamp: found.start) else { return nil }
        let step = CMTimeMaximum(first.currentSampleDuration, CMTime(value: 1, timescale: 60))
        while at < start {
          let hold = CMTimeMinimum(step, start - at)
          try slot.insertTimeRange(CMTimeRange(start: found.start, duration: hold), of: track, at: at)
          at = at + hold
        }
      }
      try slot.insertTimeRange(found, of: track, at: start)
    }
    guard let export = AVAssetExportSession(asset: composition, presetName: AVAssetExportPresetPassthrough) else { return nil }
    try await export.export(to: out, as: .mp4)
    let written = try await AVURLAsset(url: out).load(.duration)
    guard abs(written.seconds - Double(duration) / 1000) < 0.1 else { throw HelperError("Copied movie duration changed") }
    return ["durationMs": duration, "copied": true]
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
