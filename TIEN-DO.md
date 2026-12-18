# Tiến độ M0 · 2026-12-08

**M0: lát cắt kỹ thuật đã quay thật và ghép thành công; toàn mốc còn pending nghiệm thu.** Prototype tạo được MP4 H.264/AAC từ màn hình + tiếng endpoint mặc định thành hai đoạn. Còn thiếu kiểm tra riêng Zoom/Meet, đồng bộ A/V có mốc thử và phát trong Windows Media Player.

## Máy đích

| Hạng mục | Kết quả |
|---|---|
| Hệ điều hành | Windows 10 Home Single Language (`CoreSingleLanguage`) 22H2 x64, build 19045.6466. Màn hình chính báo 1536×864 qua Windows Forms. |
| GPU | NVIDIA Quadro T1000, driver 32.0.15.8092. Intel UHD Graphics 630, driver 31.0.101.2135. Đọc registry vì CIM bị từ chối (`0x80041003`). |
| Âm thanh | `Audiosrv` và `AudioEndpointBuilder` đang chạy. Registry MMDevices có một endpoint phát và một endpoint thu báo trạng thái `1` (active). Endpoint mặc định và dữ liệu WASAPI chưa được kiểm tra bằng phiên ghi. Phép dò chỉ đọc registry và trạng thái dịch vụ. |
| WGC | Có `GraphicsCapture.dll`, lớp `GraphicsCaptureSession` đã đăng ký và phân giải được. Lệnh gọi `IsSupported()` trả lỗi WinRT `0x8007000E` trong phiên PowerShell này. Chưa xác nhận có thể thu bằng WGC. |
| Loopback | Có `Mmdevapi.dll`. Prototype triển khai WASAPI endpoint loopback cho thiết bị phát mặc định. Process loopback và khả năng cô lập theo tiến trình chưa được xác minh. |
| Encoder | Có Media Foundation và DLL H.264/AAC. FFmpeg 9.0.2 có `h264_mf` và `aac_mf`, cả hai mã hóa thành công mẫu tổng hợp 2 giây. Chưa xác định đường mã hóa phần cứng. Cấu hình MP4 của prototype dùng `libx264` và `aac`. |
| Công cụ | Rust/Cargo 1.99.1, target `x86_64-pc-windows-gnu`. Có FFmpeg/ffprobe 9.0.2 và `wmplayer.exe`. Bản FFmpeg có `gdigrab` và thiếu đầu vào WASAPI. Không tìm thấy Windows SDK trong đường dẫn Windows Kits chuẩn. Toolchain thiếu thành phần rustfmt. |

Các lệnh kiểm tra môi trường gồm `rustc -vV`, `cargo --version`, `ffmpeg -version`, `ffprobe -version`, `ffmpeg -devices`, `ffmpeg -encoders`, `ffmpeg -h demuxer=gdigrab`, `sc.exe query Audiosrv`, `sc.exe query AudioEndpointBuilder`, và các truy vấn chỉ đọc vào registry Windows NT, lớp Display và MMDevices.

## Prototype và phép đo

- Thêm `Cargo.toml`, `Cargo.lock`, `src/main.rs` và `src/wasapi.rs`. Cargo không có dependency. FFmpeg và ffprobe có sẵn được gọi lúc chạy thử. Nhánh ghi thật dùng GDI cho màn hình chính và WASAPI loopback cho tiếng phát trên endpoint mặc định. Một encoder chạy liên tục, cắt gần 30 giây, rồi FFmpeg ghép lại bằng stream copy. Đây là đường thử trên máy hiện tại.
- `cargo check --offline`, `cargo test --offline` (1/1), `cargo build --release --offline` đều qua. `cargo fmt --check` bị chặn vì thiếu rustfmt. Không cài thêm công cụ.
- Chạy chế độ tổng hợp với thư mục kết quả đã tồn tại trả mã lỗi; SHA-256 của `joined.mp4` giữ nguyên.
- Đã sửa lỗi COM vtable trong `src/wasapi.rs`: `IAudioClient::GetService` nằm sau sáu phương thức của `IAudioClient`, không phải năm. Trước sửa, WASAPI dừng ở HRESULT `0x88890011`.
- Phép thử ghép thật đầu tiên nhận được 60,021 s tiếng nhưng GDI báo `Failed to capture image (error 5)` sau khoảng 8,13 s hình. Thử riêng GDI trong 60 s tới `NUL` chạy hết; lần thử ghép kế tiếp vào `m0-quay-that-4` tạo hai đoạn và `joined.mp4`.
- `m0-quay-that-4\joined.mp4`: H.264 1920×1080, hình dài 60,000 s; AAC dài 60,021 s; lệch điểm bắt đầu metadata 21,354 ms. `ffmpeg -v error -xerror -i ... -map 0:v:0 -map 0:a:0 -f null NUL` giải mã hết không báo lỗi. Trong WASAPI có một cờ gián đoạn; cần đo bằng xung đồng bộ để biết ảnh hưởng thực, không suy diễn thời lượng track là đồng bộ.
- Tiếng nguồn của lần thử là sóng sine 880 Hz do FFplay phát qua endpoint mặc định, không phải cuộc họp. Tệp đã tạo chứa nội dung màn hình trong thời gian thử; giữ nguyên tại `m0-quay-that-4\joined.mp4`, không tự xóa. Lệnh thử kết thúc với trạng thái tiến trình không nhất quán với thông báo MP4 hoàn tất; cần xác minh mã thoát ở lượt tự động hóa kế tiếp.
- `cargo run --release --offline -- synthetic m0-tong-hop` chạy cùng chế độ đã thử trực tiếp với bản release trong thư mục tạm. `ffprobe -v error -show_entries stream=codec_name,codec_type,start_time,duration -of compact <mp4>` và `ffmpeg -v error -xerror -i <mp4> -map 0:v:0 -map 0:a:0 -f null NUL` dùng để đọc track, đo thời lượng và kiểm tra giải mã.
- Đo ở lần thử cuối: đoạn đầu **30,037 s**, đoạn sau **30,000 s**, MP4 ghép **60,021 s**. Cả ba giải mã được hình và tiếng. Bản ghép có 1.800 gói H.264 và 2.814 gói AAC. Kết quả ở `%TEMP%\quay-m0-synthetic-0816d0215da448faa627d2a2e89035e6\joined.mp4`.
- `ffprobe -v error -show_packets -show_entries packet=pts_time,duration_time,flags -of json <mp4>` cho thấy khung khóa thứ hai ở PTS **30,021354 s**. Trong khoảng 29,92–30,12 s, sai khác lớn nhất giữa PTS hai gói liền nhau và thời lượng gói trước là **0,001 ms** trên cả hai track theo độ làm tròn của ffprobe. Đây là phép đo timestamp của mẫu tổng hợp.
- Mẫu 640×360/30 fps và sine 48 kHz chạy với `ffmpeg -stats_period 0.001 -progress pipe:1 … -t 2 -f null NUL`. Một lượt đo từ khi gọi lệnh đến báo cáo đầu tiên có `frame > 0` cho **208 ms** với `libx264/aac` và **138 ms** với `h264_mf/aac_mf`. Số đo gồm khởi chạy tiến trình, nguồn tổng hợp và báo cáo tiến độ. Chưa đo riêng khởi tạo encoder hoặc các mốc đầu/cuối khi quay thật.

## Nghiệm thu trên máy đích

1. Khi chủ động thử, chỉ để nội dung kiểm tra trên màn hình chính. Phát tín hiệu thử liên tục qua thiết bị phát mặc định trong hơn 60 giây, rồi chạy lệnh dưới đây với tên thư mục đầu ra mới trên NTFS. Lệnh quay toàn bộ màn hình chính và toàn bộ tiếng qua thiết bị phát mặc định. Nhánh này chỉ được kích hoạt bằng đối số ghi rõ bên dưới. Nếu không có gói WASAPI trong 5 giây, chương trình báo lỗi; dữ liệu đã ghi được giữ lại.

   ```powershell
   cargo run --release --offline -- record-primary-with-system-audio m0-quay-that
   ```

2. Mở `m0-quay-that\joined.mp4` bằng Windows Media Player. Xác nhận thấy hình và nghe tín hiệu thử ở cả hai phía mốc 30 giây, đo độ lệch hình–tiếng và khoảng hụt thật. Prototype chưa đồng bộ hai thiết bị theo một đồng hồ chung. Dùng tín hiệu thử có mốc hình và âm đồng thời để đo.
3. Kiểm tra lại WGC trong phiên desktop tương tác và xác minh process loopback trước khi thử cô lập Zoom/Meet theo kế hoạch. Nếu chỉ cô lập được cây tiến trình trình duyệt, nhãn phải nói rõ có thể gồm tab khác. Khi không xác nhận được nguồn theo ứng dụng, người dùng phải chủ động chọn tiếng toàn máy hoặc chọn quay không có tiếng máy trong bản có giao diện.

## Rà soát trước khi qua mốc

- Chưa chạy lệnh thu thật trong phiên này để tránh tự ý ghi màn hình/âm thanh đang mở của người dùng. Người dùng cần chủ động phát nội dung thử không nhạy cảm và chạy lệnh ở mục trên, sau đó mở MP4 để xác nhận.
- Prototype là công cụ kiểm chứng, **chưa phải ứng dụng giao cho người dùng**: chỉ chọn màn hình chính qua GDI, chỉ thu loopback của thiết bị phát mặc định, thời lượng thử cố định khoảng 60 giây, và gọi `ffmpeg`/`ffprobe` ngoài qua PATH. Chưa có UI, chọn cửa sổ/vùng, thu micro, tự nối lại, hay đóng gói một file độc lập.
- Chưa kiểm chứng thu riêng Zoom/Meet, chuyển tiếp endpoint khi rút tai nghe, lệch hình–tiếng thật hoặc phục hồi sau khi tiến trình bị ngắt. WGC lỗi trong phiên dò; cần kiểm tra lại ở phiên desktop tương tác.
- **Cổng hiện tại:** lát cắt ghi thật (hình + loopback endpoint mặc định + hai đoạn + ghép/giải mã) đã chạy được. Toàn bộ M0 vẫn còn thiếu kiểm tra trực tiếp Zoom desktop/Meet, xác minh phát clip trong Windows Media Player, đo lệch bằng mốc đồng bộ, và kiểm tra lại WGC/process loopback trong phiên tương tác. Chưa coi thu riêng Zoom/Meet là có sẵn. Bản sản phẩm cần giải quyết phụ thuộc FFmpeg ngoài; không tự nhúng hoặc cài công cụ/dependency mới nếu chưa được cho phép.
- `eframe-0.32.3` đã được người dùng cho phép và được thêm từ Cargo cache; không tải dependency mới ngoài phạm vi đó.

## Tiến độ M1 · 2026-12-08

**Đã triển khai chọn nguồn và xem trước. M1 chưa qua nghiệm thu trên desktop tương tác.**

- `Cargo.toml` và `Cargo.lock` dùng eframe 0.32.3 từ cache. `src/main.rs` mở Phòng quay khi chạy không đối số và giữ hai lệnh CLI M0. `src/ui.rs` có chế độ Cuộc họp/Hướng dẫn, khung xem trước và thiết lập nguồn.
- `src/capture.rs` cập nhật danh sách Win32 và lấy pixel từ nguồn đã chọn bằng GDI trên luồng riêng. Ảnh chỉ ở bộ nhớ. Khi nguồn lỗi, đóng, thu nhỏ hoặc ngắt kết nối, giao diện xóa ảnh cũ và báo trạng thái. `src/region.rs` quy đổi vùng kéo ngược hoặc vượt mép sang pixel trong một màn hình, giữ tỉ lệ ảnh và hỗ trợ hủy bằng Esc qua giao diện.
- GDI lấy ảnh màn hình bằng BitBlt nên có thể thấy cả cửa sổ Phòng quay. PrintWindow phụ thuộc ứng dụng đích, có thể chỉ trả khung đen với nội dung tăng tốc GPU hoặc được bảo vệ. Nếu lệnh còn kẹt sau khi báo quá thời gian, luồng xem trước chỉ nhận yêu cầu mới khi lệnh đó trả về. [Tài liệu BitBlt](https://learn.microsoft.com/en-us/windows/win32/api/wingdi/nf-wingdi-bitblt), [tài liệu PrintWindow](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-printwindow).
- Dùng tọa độ màn hình vật lý có dấu với Per Monitor V2 (Windows 10 1703+). Chưa xác minh màn hình phụ khác DPI hoặc ngắt/kết nối lại trong phiên tương tác. Cần phiên desktop có quyền đọc nguồn. Nội dung bị Windows hạn chế có thể cho ảnh đen hoặc lỗi. [Tài liệu DPI của Windows](https://learn.microsoft.com/en-us/windows/win32/hidpi/dpi-awareness-context).
- WGC cung cấp khung hình qua Direct3D và hỗ trợ bật/tắt con trỏ từ Windows 10 2004. Bản GDI hiện tại lấy từng ảnh và chưa có tùy chọn con trỏ. [Tài liệu WGC](https://learn.microsoft.com/en-us/windows/apps/develop/media-authoring-processing/screen-capture), [API con trỏ](https://learn.microsoft.com/en-us/uwp/api/windows.graphics.capture.graphicscapturesession.iscursorcaptureenabled).
- `cargo test --offline` (6/6) và `cargo build --release --offline` qua sau rà soát. Đã mở GUI release 5 giây; process còn sống và có HWND, sau đó đóng GUI bình thường. Chưa tự thao tác chọn nguồn/vùng hoặc xem nội dung preview. `cargo fmt --check` chưa chạy được: `cargo-fmt` không có trong toolchain (`rustup component add rustfmt` sẽ cài thêm thành phần; chưa cài).
- **M1 đã triển khai, nghiệm thu tương tác còn một phần.** Chưa thử ba lựa chọn, kéo vùng, Esc, DPI màn hình phụ hoặc mất nguồn bằng thao tác GUI thực tế. Bước tiếp theo là M2: thu/đo micro và tiếng máy tách nguồn, báo mất nguồn và thử kết nối lại. Chưa có ghi âm từ GUI.

## Tiến độ M2 · 2026-12-08

**Đã triển khai kiểm tra hai nguồn WASAPI trong GUI. M2 chờ nghiệm thu trên endpoint thật do người dùng chủ động.**

- `src/main.rs`, `src/ui.rs`, `src/ui/audio.rs` thêm phần âm thanh vào GUI M1. Có thể bật/tắt tiếng máy và micro độc lập, chọn endpoint phát/thu theo tên, xem endpoint mặc định hiện tại và bấm **Kiểm tra âm thanh** để mở các nguồn đã chọn. Dừng kiểm tra hoặc tắt riêng nguồn sẽ dừng phiên WASAPI tương ứng. Mỗi lựa chọn bám theo ID endpoint, kể cả khi Windows đổi mặc định.
- `src/wasapi.rs`, `src/wasapi/endpoints.rs`, `src/wasapi/preview.rs` dùng MMDevice để đọc danh sách/tên endpoint và WASAPI shared để thu loopback phát hoặc micro. Giữ lệnh CLI M0 và mã capture hình M1. WASAPI chuyển mẫu sang PCM 16-bit stereo 48 kHz. `src/audio.rs` đo đỉnh dBFS trên các khoảng thời gian QPC chung của hai nguồn. Khoảng thiếu mẫu về mức 0 trên meter. GUI chỉ giữ số đo trong bộ nhớ, PCM được đọc trong bộ đệm WASAPI rồi trả lại ngay. Chưa có đường ghi video từ GUI hay phép đo đồng bộ hình–tiếng đầu ra.
- Lỗi WASAPI hoặc trạng thái endpoint không còn hoạt động được báo tại nguồn tương ứng. Nguồn đó thử lại với đúng ID sau 250 ms, 500 ms, 1 s và 2 s. Bộ đếm được đặt lại sau ít nhất 5 s hoạt động liên tục. Im lặng hoặc thiếu gói tự nhiên làm meter về 0. Luồng của nguồn còn lại và preview GDI tiếp tục độc lập.
- Máy đích được xác minh bằng registry và trạng thái dịch vụ: Windows 10 Home Single Language 22H2 x64 build **19045.6466**, `Audiosrv` và `AudioEndpointBuilder` đang chạy, một endpoint phát và một endpoint thu có trạng thái active. Rust/Cargo 1.99.1, target `x86_64-pc-windows-gnu`.
- Người dùng chốt hỗ trợ **Windows 10 + Windows 11**: giữ thu toàn bộ tiếng máy trên Windows 10; chỉ bật thu theo ứng dụng trên phiên bản Windows hỗ trợ process loopback. Không tự nâng cấp Windows.
- Tài liệu Microsoft về [Application loopback](https://learn.microsoft.com/en-us/samples/microsoft/windows-classic-samples/applicationloopbackaudio-sample/) ghi yêu cầu tối thiểu Windows 10 build 20348. Máy hiện tại build 19045, nên process loopback không nằm trong nền tảng được hỗ trợ dù DLL có export/tên VAD. Thu riêng một tab Meet vẫn không được bảo đảm; hướng theo cây Chrome/Edge có thể gồm các tab khác.
- `cargo check --offline`, `cargo test --offline` (10/10) và `cargo build --offline` đều qua. Bốn test M2 dùng dữ liệu hoặc luồng giả lập cho meter, timestamp, im lặng, giới hạn nối lại và dừng riêng nguồn. Không tải mạng, thêm dependency/công cụ hoặc chạy rustfmt. Giữ nguyên Cargo, demo và kế hoạch.
- Còn chờ người dùng chủ động thử bốn tổ hợp bật/tắt, xác nhận tên/mức âm, dừng stream, im lặng tự nhiên, rút/cắm micro, đổi tai nghe và đổi endpoint mặc định trong lúc xem trước. Phiên này không chạy GUI kiểm tra âm thanh, mở micro, phát âm thử, hoặc mở Zoom/Meet. Kiểm tra cô lập ứng dụng và đồng bộ hình–tiếng đầu ra còn riêng theo kế hoạch.

### M2 · Thu theo ứng dụng

- `src/wasapi/process_loopback.rs`, `src/wasapi.rs` và `src/wasapi/preview.rs` triển khai Win32 FFI cho `ActivateAudioInterfaceAsync`. Callback COM có refcount nguyên tử và hỗ trợ `IAgileObject`. Luồng MTA lấy `IAudioClient` và `IAudioCaptureClient`, mở cây tiến trình đã chọn với PCM 16-bit stereo 48 kHz và đo mức âm như nguồn endpoint. PCM được đọc trong bộ đệm WASAPI rồi trả lại ngay.
- `src/wasapi/processes.rs` dùng `RtlGetVersion` để kiểm tra build tối thiểu **20348**. Trên Windows 10 build **19045**, hai nguồn theo ứng dụng bị vô hiệu hóa kèm lý do. Người dùng có thể chọn endpoint phát toàn máy. Lỗi kích hoạt được báo ở nguồn đã chọn, không tự chuyển sang tiếng toàn máy. [Microsoft Application Loopback Audio Sample](https://learn.microsoft.com/en-us/samples/microsoft/windows-classic-samples/applicationloopbackaudio-sample/).
- `src/ui/audio.rs` liệt kê PID gốc khả dĩ của Zoom desktop, Chrome và Edge trong phiên Windows hiện tại. Người dùng chọn PID và bấm **Kiểm tra âm thanh** để kích hoạt. Thu theo cây Chrome/Edge có thể gồm tiếng các tab khác ngoài Meet.
- `src/audio.rs` dùng chung luồng đo và lịch thử nối lại. Tắt hoặc đổi nguồn dừng luồng kiểm tra và hủy các lần thử lại. Việc thử lại kiểm tra PID lẫn thời điểm tạo tiến trình. Nếu ứng dụng mở lại với PID mới, người dùng cần chọn lại rồi bấm kiểm tra. Activation quá 5 giây dừng lượt kiểm tra và báo lỗi.
- Trên Windows 10 build 19045 x64, `cargo test --offline` (**15/15**) và `cargo build --release --offline` qua. Test bao phủ ngưỡng build, nhãn/phạm vi nguồn, trạng thái vô hiệu hóa và tham chiếu callback. GUI release mở được, có HWND, rồi đóng bình thường; không bấm nút kiểm tra âm thanh. Chưa chạy kiểm tra biên dịch trực tiếp trên Windows 11 hoặc xác minh activation, thu và đo mức âm thật trên Windows 11. Trong lượt này không mở Zoom/Meet, kiểm tra micro/tiếng máy, quay hình, tải mạng hay nâng cấp OS.

## Tiến độ M3 · 2026-12-08

**Đã triển khai lớp lưu phiên và đoạn thuần Rust trên Windows. M3 còn chờ nghiệm thu bằng đoạn media thật.**

- `src/storage.rs` tạo thư mục phiên mới theo đường dẫn caller chọn và mở lại thư mục có dấu nhận diện của ứng dụng. Tên đoạn do ứng dụng cấp theo số thứ tự. Lock `create_new` chặn writer thứ hai và được giải phóng khi `Drop`. Lock tồn dư được báo khi mở để ghi. `recover()` vẫn đọc được phiên đó để cứu dữ liệu.
- Writer ghi vào tệp `.partial` tạo riêng. Storage kiểm tra writer đã đóng handle ghi, gọi callback xác thực rồi đồng bộ và đổi tên cùng thư mục. Manifest được ghi vào tệp tạm, đồng bộ và thay thế bằng rename. Lỗi manifest sau khi đổi tên được trả kèm đoạn đã hoàn tất để caller biết đoạn vẫn phục hồi được.
- `recover()` đối chiếu các tệp mang tên hoàn tất với callback xác thực, trả theo số thứ tự, kể cả khi manifest thiếu hoặc hỏng. Các đoạn `.partial` được trả riêng để UI xử lý sau. Lượt phục hồi chỉ đọc.
- Trên Windows, `cargo check --offline`, `cargo test --offline` (**22/22**, gồm 7 test storage) và `cargo build --release --offline` đều qua. Test dùng dữ liệu giả trong thư mục tạm riêng, bao phủ thứ tự đóng và xác thực trước finalize, lỗi thay manifest sau rename, recover lặp lại, partial, chống ghi đè, tranh chấp và lock tồn dư, cùng đường dẫn không hợp lệ.
- Phần việc tiếp theo gồm nối Media Foundation/encoder, xác thực đoạn media thật, kiểm tra dung lượng và xây API ghép/xuất. Nghiệm thu M3 còn cần thử ngắt tiến trình trong lúc ghi và ghép, rồi phục hồi và xuất lại. Các mục nghiệm thu M0–M2 tiếp tục theo trạng thái ghi ở trên.

## Tiến độ M4 · encoder nền tảng

- `mf-synthetic <thu-muc-moi>` đã chạy trên Windows 10 x64 build **19045.6466**. `src/main.rs` mở nhánh CLI riêng. `src/media_foundation.rs` và `src/media_foundation/ffi.rs` nạp DLL hệ thống khi chạy nhánh này, quản lý COM/MF, ghi hình thanh màu chuyển động và sine 440 Hz bằng Sink Writer. Mỗi đoạn có 64 khung hình và 100 gói AAC.
- `src/storage.rs` dùng chung quy trình đóng, xác thực, đồng bộ đĩa và đổi tên cho đoạn và bản xuất. Source Reader xác thực hai track, số mẫu, thời lượng, timestamp và khung khóa ở đầu đoạn. Khi xuất, Source Reader chuyển các mẫu H.264/AAC đã mã hóa sang Sink Writer, kiểm tra cấu hình codec và tăng timestamp theo vị trí đoạn.
- `cargo check --offline`, `cargo test --offline` (**24/24**) và `cargo build --release --offline` đều qua. Chạy bản release với `PATH` rỗng vào thư mục mới có dấu trong `%TEMP%` trả mã 0. Chạy lại cùng đường dẫn trả mã 1 và SHA-256 của cả năm tệp giữ nguyên. Kết quả thử nằm ở `%TEMP%\quay-mf-thử-có-dấu-4bde5b90c2b74752b9d9fa53f0c756e2\joined.mp4`.
- `ffprobe` đo hai đoạn **2,133313 s/đoạn** và bản ghép **4,266646 s**. Cả ba có H.264 Constrained Baseline 640×360/30 fps và AAC LC stereo 48 kHz, hai track bắt đầu ở 0. Hình/tiếng của bản ghép dài 4,266633/4,266646 s. Hai lượt mã hóa, đóng, xác thực và ghi manifest mất **128 ms** và **107 ms** trên máy thử. `ffmpeg -v error -xerror -nostdin -i <mp4> -map 0:v:0 -map 0:a:0 -f null NUL` giải mã hết cả ba tệp.
- `ffprobe -show_packets -show_data_hash sha256` xác nhận dữ liệu từng gói nén giữ nguyên theo thứ tự đoạn. Mối ghép tại **2,133333 s** có khung khóa hình và **0 tick hụt timestamp** ở cả hai track. Sau giải mã, `ffmpeg` với `silencedetect=n=-45dB:d=0.002` đo khoảng lặng **9,42 ms** ở mối ghép, từ 2,133333 đến 2,142750 s.
- **M3 còn** xử lý khoảng lặng AAC khi đổi đoạn, kiểm tra dung lượng và thử ngắt tiến trình giữa ghi hoặc xuất rồi phục hồi/xuất lại. Cần đo mất dữ liệu và lệch A/V với đoạn dài từ nguồn thật.
- **M4 còn** nối encoder với nguồn hình/tiếng và GUI, kiểm tra phát trong trình phát Windows, đóng gói một file và chạy offline trên Windows sạch, gồm trường hợp thiếu thành phần media. Lần thử này chỉ xuất nội dung tổng hợp.

## Tiến độ M4 · nối bộ ghi vào Phòng quay

**Đã nối GUI với bộ ghi Media Foundation và lưu phiên M3. Đã kiểm tra đường mã hóa, ghép và phục hồi bằng dữ liệu tổng hợp trên Windows 10 build 19045. Nghiệm thu thiết bị thật còn lại.**

- `src/ui.rs`, `src/ui/recording.rs`, `src/ui/audio.rs` và `src/main.rs` nối thiết lập nguồn với nút Quay/Dừng, bộ đếm thời gian, xác nhận khi đóng trong lúc quay, đường dẫn lưu và nút mở video bằng trình phát mặc định Windows. Chọn nguồn chỉ đọc danh sách. Lấy hình xem trước, kiểm tra âm thanh và ghi yêu cầu thao tác riêng. Cấu hình nguồn khóa trong lúc xử lý phiên. Trạng thái Đang quay bắt đầu sau khung đầu tiên vào encoder. Bản dựng 19045 khóa nguồn ứng dụng, vẫn cho chọn endpoint phát. Trên build từ 20348, nguồn Meet theo cây Chrome/Edge có thể gồm các tab khác.
- `src/capture.rs` lấy BGRA GDI từ màn hình hoặc cửa sổ trên luồng ghi riêng. Vùng chọn được lấy trực tiếp theo tọa độ pixel của màn hình đã chọn. Đầu ra NV12 có kích thước chẵn, tối đa 1920 × 1080, giữ tỷ lệ và dùng viền đen khi kích thước cửa sổ thay đổi. Hàng đợi hình chứa tối đa 8 khung. Khi mất nguồn hình hoặc vùng hết hiệu lực, dừng ghi và hoàn tất phần có thể lưu. `PrintWindow` vẫn phụ thuộc cửa sổ đích và có thể trả khung đen hoặc bị kẹt. Bộ ghi báo quá hạn sau 3 giây, giữ các đoạn hoàn tất và chặn lượt quay hình mới trong khi lời gọi GDI cũ còn kẹt.
- `src/recording.rs`, `src/audio.rs` và `src/wasapi/preview.rs` mở các nguồn WASAPI độc lập theo ID endpoint hoặc PID và thời điểm tạo tiến trình. Dùng QPC chung để căn hình 30 fps và PCM 16-bit stereo 48 kHz. Mỗi nguồn có tối đa 96 gói chờ, báo lỗi và thử kết nối lại tối đa bốn lần theo lịch M2. Phần thiếu mẫu của một nguồn là im lặng, phần hình và tiếng còn lại tiếp tục. Gói lỗi timestamp, gián đoạn WASAPI và tải quá hàng đợi được báo riêng. PCM chỉ nằm trong bộ nhớ. Tắt cả hai nguồn tạo MP4 chỉ có hình.
- `src/media_foundation.rs` dùng Sink Writer ghi H.264/AAC, với đoạn đầy 320 khung (~10,667 giây). Dừng nguồn, lấy các mẫu còn chờ theo mốc dừng, đóng và xác thực đoạn rồi ghép mẫu nén bằng Source Reader/Sink Writer. Đoạn cuối có thể dừng giữa chừng. PCM đuôi chỉ được đệm tới ranh giới gói AAC cuối của phiên, tối đa 1023 mẫu. Dùng số khung hình để đặt lại timestamp theo một mốc chung và kiểm tra track, thời lượng, khung khóa đầu đoạn cùng tính liên tục trước khi công bố MP4.
- `src/storage.rs` kiểm tra chỗ trống trước khi mở nguồn, mỗi giây trong lúc ghi và trước khi xuất. Dự trù khoảng 40 MiB ban đầu, sau đó tính thêm dung lượng đoạn đã có để dành chỗ ghép. Các đoạn đã xác thực được giữ khi lỗi ghi hoặc hết chỗ. Phòng quay nhớ thư mục lưu gần nhất, tìm các phiên có đoạn đã hoàn tất và cho chọn phục hồi. Phục hồi giành quyền ghi độc quyền, kể cả khi còn lock của tiến trình cũ. Tệp dở và kết quả cũ được giữ. Nếu tên `joined.mp4` hoặc tệp tạm của nó đã có, lượt phục hồi dùng tên mới `recovered-NNN.mp4`.
- `cargo test --release --offline -- --nocapture` **31/31**, `cargo check --release --offline` và `cargo build --release --offline` đều qua. Test kiểm tra crop tọa độ âm, chuyển BGRA sang NV12, chuyển trạng thái, căn QPC và trộn mẫu. Test encoder của GUI xuất được video 1920 × 1080 chỉ có hình và phục hồi hai đoạn 320 × 180 có tiếng với lock tồn dư, đoạn đang ghi và bản ghép dở. `ffprobe` đọc bản phục hồi có 343 khung H.264, 536 gói AAC, thời lượng track tương ứng 11,433300 s và 11,434646 s. `ffmpeg -v error -xerror -nostdin` giải mã hết các đoạn và bản xuất.
- `mf-synthetic` chạy bằng file release với `PATH` rỗng và thư mục có dấu, mã thoát 0. Hai đoạn 64 khung/100 gói AAC mỗi đoạn ghép thành 128 khung/200 gói. `ffprobe` xác nhận hash từng gói giữ nguyên theo thứ tự và `ffmpeg` giải mã hết. CLI M0 `synthetic` vẫn chạy và xác thực clip 60,021 s. Test chỉ dùng dữ liệu tổng hợp. `objdump -p` trên file release chỉ liệt kê DLL Windows trong bảng import. GUI ghi và ghép bằng DLL Media Foundation của hệ thống, còn hai lệnh thử M0 giữ quy trình FFmpeg trước đây.
- **Giới hạn AAC**. Tệp CLI và tệp theo đường ghi GUI đều có khung khóa hình và 0 tick hụt timestamp ở cả hai track tại mối ghép. Với sine 440 Hz, `silencedetect=n=-45dB:d=0.002` đo khoảng lặng 9,42 ms từ 2,133333 s ở mẫu CLI và từ 10,666667 s ở mẫu theo đường ghi GUI. Mỗi đoạn khởi động encoder AAC độc lập nên mối ghép giữ hiệu ứng priming/chuyển đoạn trong dữ liệu đã mã hóa. Ghép giữ nguyên gói nén và timestamp, không chèn im lặng tại mối ghép của đoạn đầy.
- **Còn nghiệm thu**. Quay từ GUI với ba lựa chọn hình và bốn tổ hợp âm thanh, DPI màn hình phụ, thiết bị rút/cắm, cô lập Zoom/Meet trên Windows 11, tải 1080p trong phiên dài, lệch A/V bằng tín hiệu đồng bộ, ổ đầy, ngắt tiến trình thật giữa ghi hoặc xuất và khởi động lại. Cần thử mở MP4 trong trình phát Windows, chạy file exe trên Windows sạch và kiểm tra bản Windows thiếu thành phần Media Foundation. Phép thử phục hồi hiện tại dựng lại trạng thái sau sự cố trên đĩa bằng tệp tổng hợp.

## Mở rộng giao diện theo mẫu HTML · đang thực hiện

- Người dùng đã duyệt bổ sung thư viện lọc video, chụp ảnh, cài đặt nguồn/chất lượng, webcam PiP, chú thích, con trỏ, zoom theo con trỏ bằng phím tắt, âm thanh nhấp chuột, tạm dừng, đếm ngược và cảnh báo. Chỉ báo hoàn thành từng tính năng khi đã nối với đầu ra thật.
- Đã làm: `src/ui/recording.rs` lọc các MP4 trong thư mục lưu theo Hướng dẫn/Cuộc họp. `src/recording.rs` lưu nhãn `purpose.txt` trong phiên mới; video cũ không có nhãn chỉ nằm ở Tất cả. Thư viện quét lại sau khi phiên ghi/khôi phục kết thúc.
- `src/ui/screenshot.rs` chụp nguồn đang xem trước, cắt đúng vùng nếu có và lưu BMP bằng tên mới trong thư mục đã chọn. Nút Chụp ảnh chỉ hoạt động khi có nguồn hợp lệ; ghi trên luồng riêng, không ghi đè. Đây là BMP, không phải PNG. Chưa thử nút này bằng desktop tương tác.
- `cargo test --offline`: 33/33; `cargo build --release --offline`: qua. Không ghi hình hay bật micro thử trong lượt này.
- **Tiếp theo:** hoàn thiện Cài đặt/chất lượng thực; rồi thiết kế luồng hình/tiếng chung để zoom, đánh dấu và âm nhấp xuất hiện đúng trong cả xem trước và MP4. Webcam PiP và chú thích cần thu/composite pixel trước khi mã hóa; không thêm nút giả. Chỉ sau đó xem xét 60 fps với phép đo thực. Các mục này **chưa triển khai**.

### Mở rộng · triển khai tiếp

- `src/effects.rs`, `src/capture.rs`, `src/recording.rs`, `src/ui.rs`: khung hình GDI vẽ con trỏ thật, chú thích bút/mũi tên/khung/chữ và vòng nhấn; zoom 2× theo vị trí con trỏ khi nhấn Ctrl+Alt+Z (có thể đổi Z/X/Q trong Cài đặt). Preview khi đang ghi lấy từ khung đã xử lý trước NV12, cùng dữ liệu với MP4. Tiếng nhấp là PCM tạo trong chương trình, trộn theo mốc QPC, không phát qua loa. Có bật/tắt và âm lượng. Phát hiện nhấp bằng `GetAsyncKeyState`; chưa kiểm tra trường hợp nhấp rất nhanh khi ứng dụng khác cũng đọc trạng thái phím.
- Webcam PiP dùng Media Foundation hệ thống trong `src/media_foundation/webcam.rs`, chỉ mở khi người dùng tích chọn; lấy RGB32, xử lý stride rồi ghép vào ảnh trước khi mã hóa. Nếu chưa có khung webcam thì không bắt đầu phiên quay; nếu nguồn lỗi, khung PiP không giữ ảnh cũ. Chưa thử với webcam/driver thật; chưa có lựa chọn nhiều webcam (dùng thiết bị đầu tiên).
- Nút quay đếm ngược 3 giây, có Hủy. Tạm dừng giữ nguyên số khung và chuyển mốc nguồn khi tiếp tục; dừng trong lúc tạm dừng vẫn hoàn tất các đoạn đã ghi. Có trạng thái/hẹn giờ theo FPS, cảnh báo mất nguồn và số khung bỏ. Cài đặt cho 30/60 fps; MF đã mã hóa/xác thực 60 fps với âm thanh 320×180 và 1080p hình tổng hợp. Mẫu 1080p/60 gồm 30 khung tĩnh mất 154 ms trên máy thử, **không thay thế phép đo thu màn hình thật**.
- `src/ui/screenshot.rs` đã ghép chú thích/vùng/webcam vào BMP; không ghi đè. Bộ lọc thư viện tiếp tục dựa vào nhãn phiên mới.
- `cargo test --offline` 40/40 ở lượt trước; test 1080p/60 mới đạt riêng (1/1). Cần chạy lại toàn bộ và build release sau thay đổi cuối.
- **Còn nghiệm thu thiết bị thật**: phím tắt khi ứng dụng nền, nhấp rất nhanh, âm thanh nhấp trong MP4, zoom/nhấn/chú thích/vùng/ảnh BMP, webcam PiP và quyền camera, tạm dừng với micro/tiếng máy, tải 1080p/60 lâu và lệch A/V. Không tự quay màn hình, mở micro/webcam hay đọc nội dung riêng tư của người dùng. Trước khi coi hoàn tất sản phẩm cần người dùng chủ động thử bằng nguồn không nhạy cảm và kiểm tra MP4.

### Kiểm tra kết thúc lượt mở rộng

- `cargo test --offline`: **41 đạt, 2 bỏ qua mặc định**; hai bài bỏ qua đã chạy riêng có chủ đích và đều đạt. `cargo build --release --offline` qua; mở `.exe` release 3 giây, giao diện phản hồi và đóng bình thường.
- Bài test cửa sổ tự tạo (chỉ nội dung thử, không micro/webcam) ghi bằng GDI + Media Foundation, có chú thích khung/chữ, tạm dừng 400 ms rồi tiếp tục. MP4 `...\quay-1796811505519-21956-0\joined.mp4` là H.264 30 fps, dài 0,8333 s thay vì khoảng 1,2 s đồng hồ thật. Không tự dọn video test. Bài đọc metadata webcam không bật nguồn, trả tên `Integrated Webcam`.
- Bộ mã hóa 1080p/60 tổng hợp 30 khung tĩnh chạy 154 ms, nhưng không đại diện cho cảnh thực hoặc phép đo tải dài. Giao diện hiển thị cảnh báo khi chọn 60 fps và số khung bỏ thực tế.
- **Chưa thể nghiệm thu webcam/micro và âm nhấp từ thao tác thật khi chưa được người dùng chủ động cho thử bằng nội dung không nhạy cảm.** Đừng báo hai đường thiết bị này đã qua nghiệm thu chỉ dựa vào test tổng hợp. Chưa xác minh webcam RGB32 trên driver máy này, hướng ảnh/hotspot con trỏ trong MP4, phím tắt toàn hệ thống khi ứng dụng nền, cảnh báo âm thanh khi rút thiết bị hoặc phát video bằng Windows Media Player. Không tự mở các thiết bị riêng tư trong phiên kế tiếp.

### Thử thiết bị có sự đồng ý · 2026-12-09

- Người dùng cho phép một lượt thử webcam và micro tối đa 10 giây trên cửa sổ giả lập, giữ file TEMP. Lượt 3 giây đầu webcam chưa trả hình nên không mở micro; bổ sung trạng thái theo từng bước ở `src/media_foundation/webcam.rs`, được cho phép thử lại. Lượt sau hoàn tất trong khoảng **6,11 giây**.
- Chỉ ghi cửa sổ do bài thử tạo (không ghi toàn màn hình/tiếng máy); có PiP webcam tích hợp và đầu vào micro mặc định, tạm dừng 0,5 giây. MP4 `C:\Users\Admin\AppData\Local\Temp\quay-1796811807804-27288-0\joined.mp4`: H.264 550×314/30 fps **2,999967 s**, AAC **3,007979 s**. `ffmpeg -v error -xerror -nostdin` giải mã cả hình/tiếng không báo lỗi. Không tự xóa file và không xem/nghe nội dung riêng tư của webcam/micro.
- Test âm nhấp tạo nội bộ không mở thiết bị: MP4 H.264/AAC giải mã/xác thực; `volumedetect` trên đoạn tổng hợp đo đỉnh **−18,3 dB**. Đây chưa phải thử nhấp chuột thật trong GUI.
- `cargo test --offline`: **42/42 đạt**, hai test mở cửa sổ/đọc tên webcam bỏ qua mặc định đã chạy riêng. `cargo build --release --offline` qua. Bản chạy ở `target\release\quay-man-hinh-m0.exe`. Chưa chứng thực hình webcam đúng chiều hoặc giọng micro nghe được bằng mắt/tai; người dùng cần tự mở MP4 thử nếu muốn xác nhận. Chưa thử Zoom/Meet hay phiên dài 1080p/60.

### Đóng gói portable v2

- Giữ nguyên `target\release\quay-man-hinh-LTV-v1.exe/.rar` và tiến trình `quay-man-hinh-m0.exe` đang mở; không ép đóng hoặc ghi đè. Thêm binary `phong-quay-ltv-v2` trỏ tới `src/main.rs` trong `Cargo.toml`, build release riêng với `-C link-arg=-mwindows` để cửa sổ giao diện không kèm console. Nếu GUI không mở được, `src/main.rs` báo lỗi qua MessageBox.
- File giao: `dist\PhongQuay-LTV-v2.exe` (14.824.471 byte) và `dist\PhongQuay-LTV-v2.zip` (5.546.448 byte; chỉ chứa exe). ZIP không phải bộ cài; chạy trực tiếp trên Windows 10/11. GUI dùng DLL Windows/Media Foundation, không gọi FFmpeg; hai lệnh kiểm thử CLI cũ vẫn phụ thuộc FFmpeg nếu cố dùng chúng.
- `cargo test --offline` trước đóng gói: 42 đạt, 2 bỏ qua mặc định (đã chạy riêng); `cargo rustc --release --bin phong-quay-ltv-v2 --offline -- -C link-arg=-mwindows` qua. `objdump -p` báo Windows GUI subsystem; không thấy DLL bên thứ ba trong import table. SHA-256 của exe trong `dist` trùng bản vừa build. Mở exe trong `dist` từ thư mục tạm với PATH chỉ gồm Windows, tiến trình phản hồi sau 3 giây và đóng bình thường. Chưa thử Windows sạch khác máy hoặc phiên dài.

### Bổ sung v2.1

- Chọn kiểu camera PiP **Tròn** hoặc **Vuông bo góc** ngay dưới trạng thái webcam, mặc định vuông bo góc. Viền trắng và mép hòa trộn với nền; cùng một hàm ghép ảnh áp dụng cho xem trước, MP4 và BMP.
- Thư viện video có **Mở thư mục** và **Xóa** cho từng MP4; hộp xác nhận nêu rõ chỉ xóa file MP4 được chọn, không xóa các đoạn/dữ liệu phiên khác. Có nút mở nhanh thư mục lưu ở cột thiết lập. Không xóa video thật trong lúc phát triển.
- `cargo test --offline --quiet`: 44 đạt, 2 bỏ qua theo thiết kế. Đã build bản Windows GUI release và đóng gói `dist\PhongQuay-LTV-v2.1.exe` cùng `.zip`, không ghi đè v2. File exe mở từ thư mục tạm với PATH chỉ gồm Windows, phản hồi và đóng bình thường. Chưa thử bấm nút xóa với dữ liệu thật hoặc kiểm tra kiểu camera qua webcam thật trong phiên này.

### Bản thử v2.2 · hiệu ứng zoom và lỗi bật webcam

- Zoom chuyển tiếp mượt khoảng 0,2 s theo khung hình thực; nhãn `1×/2×` hiện khoảng 1 s ngay trên hình dùng chung cho preview và MP4. Không thay đổi nguồn ghi hay khởi động micro.
- Theo sự đồng ý của người dùng, thử webcam tối đa 10 s và không lưu ảnh/âm thanh: lần đầu webcam trả khung; lần kế tiếp chờ quá 5 s ở bước đọc khung đầu tiên, nhưng tiến trình **không** tự đóng. Chưa tái hiện được lỗi GUI “đóng ngay khi tích webcam”, không có bản ghi lỗi tương ứng trong Application Event 1000 ba ngày gần đây. Bổ sung chặn mở chồng luồng camera khi luồng cũ đang dừng và chuyển Rust panic trong luồng camera thành trạng thái lỗi; lỗi native/driver vẫn có thể thoát tiến trình.
- `cargo test --offline --quiet`: 46 đạt, 3 test chủ động dùng thiết bị bị bỏ qua mặc định; test webcam thực đã chạy riêng, lần thử thứ hai không đạt do không nhận khung trong 5 s. Release GUI build qua, đóng gói `dist\PhongQuay-LTV-v2.2.exe/.zip` không ghi đè v2.1; EXE mở từ thư mục tạm, phản hồi sau 3 s và đóng được. **Không khẳng định đã sửa dứt điểm lỗi đóng ứng dụng khi bật webcam**; cần người dùng thử nút trên v2.2 và cung cấp dấu vết lỗi nếu vẫn xảy ra.

### Bản thử v2.3 · chẩn đoán Xem trước màn hình

- Người dùng đồng ý thử một khung màn hình chính, không bật webcam/micro và không lưu ảnh/video. `primary_monitor_preview_smoke_test` đọc được **1920×1080 trong 129 ms**, chỉ giữ ảnh trong bộ nhớ. Việc này xác nhận đường GDI chụp một khung trên máy hiện tại chạy được; không tái hiện được thao tác nút trong GUI.
- `src/ui.rs` bắt panic Rust khi chuyển Snapshot thành texture xem trước và hiện thông báo có chi tiết thay vì làm sập ứng dụng. Đây là bảo vệ/thu thập lỗi, chưa chứng minh là nguyên nhân gốc; lỗi native/driver có thể không bắt bằng `catch_unwind`.
- `cargo test --offline --quiet`: 46 đạt, 4 bỏ qua mặc định. GUI release build qua, `dist\PhongQuay-LTV-v2.3.exe/.zip` tạo riêng không ghi đè bản trước; EXE mở phản hồi và đóng bình thường. Không xác nhận được thao tác bấm “Xem trước” thật vì phiên này không có điều khiển GUI. Cần người dùng thử v2.3 với Toàn màn hình; nếu còn tắt, cần thông báo chi tiết mới (nếu có) và xác nhận tiến trình biến mất hay chỉ cửa sổ đóng.

### Bản thử v2.4 · phản hồi xem trước và điều khiển quay

- Bản v2.3 cho thấy thao tác GDI đọc màn hình thành công; nút UI chưa được thao tác trực tiếp. `Xem trước` tiếp tục giữ trạng thái “Đang lấy khung hình/Đang chờ khung hình”, lỗi được hiện dưới khung. Thêm bắt Rust panic ở khâu chuyển khung sang texture để báo lỗi, không im lặng.
- Nút Bắt đầu quay đặt giữa, tăng kích thước; đếm 3–2–1 hiển thị lớn giữa khung xem trước, có nút hủy phía thanh điều khiển.
- `cargo test --offline --quiet`: 46 đạt, 4 ignored. Release GUI build qua; `dist\PhongQuay-LTV-v2.4.exe/.zip` mở từ thư mục tạm, phản hồi và đóng bình thường. Cần người dùng thử nút Xem trước và căn giữa/đếm ngược trên máy; chưa thể nghiệm thu click GUI từ phiên này.

### Bản thử v2.5 · sửa xem trước khi bật webcam

- Nguyên nhân xác định: `capture::snapshot()` thu nhỏ texture xem trước tối đa 1280×720 nhưng giữ `Snapshot.size` là kích thước nguồn. `Studio::show_snapshot()` ghép PiP vào vector pixel của texture đã thu nhỏ bằng kích thước nguồn; với nguồn 1920×1080, phép ghép có thể truy cập vượt vector. Khi chưa có camera thì đường lỗi này không chạy; khi webcam bật, v2.4 bắt panic và kết thúc xem trước.
- `src/effects.rs::webcam_preview` giờ lấy kích thước trực tiếp từ `ColorImage` rồi ghép PiP vào texture preview đúng kích thước; kích thước nguồn gốc vẫn giữ riêng để căn khung/vùng. Test hồi quy dùng texture preview 1280×720 cho nguồn lớn.
- `cargo test --offline -- --test-threads=1`: 47 đạt, 4 ignored. Chạy song song từng gặp lỗi chia sẻ file tạm Win32 (sharing violation) ở hai test encoder; từng test đạt khi chạy riêng, toàn bộ đạt khi tuần tự. `cargo rustc --release --bin phong-quay-ltv-v2 --offline -- -C link-arg=-mwindows` qua. GUI v2.5 mở phản hồi và đóng bình thường; chưa mở camera hoặc thao tác GUI thật trong lượt này.
- Portable cập nhật: `dist\PhongQuay-LTV-v2.5.exe/.zip`; giữ nguyên các bản cũ.

### Bản thử v2.6 · vị trí webcam PiP

- Thêm chọn 4 góc (trên trái/phải, dưới trái/phải) bên cạnh kiểu viền camera. Vị trí dùng chung cho xem trước, MP4 và BMP; mặc định dưới phải. Không di chuyển tự do bằng kéo, chỉ chọn một trong bốn góc.
- `cargo test --offline -- --test-threads=1`: 48 đạt, 4 ignored. Release GUI build qua; v2.6 portable mở phản hồi và đóng bình thường. Chưa bật thiết bị camera thật để nghiệm thu.

### v3.1.0 · tìm và lưu lại video đã hoàn tất

- Thanh ghi hiện **Đang hoàn tất video…**, rồi giữ kết quả **Đã lưu video** kèm tên tệp, vị trí và các nút **Xem video**, **Mở vị trí video**, **Lưu bản sao…**. Kết quả trước vẫn hiện khi bắt đầu phiên mới. Explorer chọn đúng MP4 còn tồn tại. Các nút báo rõ khi tệp không còn hoặc Windows chưa có ứng dụng mặc định để xem MP4.
- Thư viện có **Làm mới**, hộp chọn thư mục Windows, ngày giờ sửa, tên, dung lượng, bộ lọc và **Tải thêm video**. Thư mục đang duyệt độc lập với thiết lập ghi và danh sách phục hồi. Danh sách nhận MP4 nằm trực tiếp trong thư mục và đầu ra ghép/phục hồi từ các phiên, bỏ qua đoạn ghi của phiên.
- Hộp **Lưu bản sao…** báo khi hủy và hỏi trước khi thay thế tệp đích. Luồng nền kiểm tra đường dẫn và định danh tệp, ghi tệp tạm rồi mới chuyển thành MP4 đích. Phép thử xác nhận bảo toàn video gốc kể cả khi đích là tên khác trỏ cùng tệp. Giữ nguyên bộ ghi và xuất video.
- Test trước sửa tái hiện thư viện chỉ thấy 20/23 mục và bỏ sót MP4 trực tiếp. Codex chạy sau sửa đạt **54**, có **4** test bỏ qua mặc định. Lượt nghiệm thu chạy lại: **53 đạt, 1 lỗi, 4 bỏ qua**; test encoder `production_encoder_exports_a_single_1080p_frame_without_audio` lỗi Finalize `0xC00D4A44`, sau đó chạy riêng đạt. Chưa xác định nguyên nhân lỗi không ổn định của bộ mã hóa; không sửa bộ ghi ngoài phạm vi.
- Checkout thực tế có bản V3 và binary `phong-quay-ltv-v3`, nên bản tính năng mới dùng **3.1.0** cho Cargo, tiêu đề và gói phát hành; không dùng bản v2.7.0 do Codex tạo lúc đầu làm bản bàn giao.
- Còn cần thử trực tiếp trên Windows với MP4 mẫu: xem video, Explorer chọn đúng tệp, hộp chọn thư mục, hủy và xác nhận ghi đè trong luồng lưu bản sao. Không mở camera/micro, quay màn hình hay sửa video thật trong lượt này. Tra cứu hướng dẫn UI và rà checklist thành công ở lượt nghiệm thu.
- Nghiệm thu cuối v3.1.0: `cargo test --offline ui:: -- --test-threads=1` **11/11 đạt**; `cargo rustc --release --bin phong-quay-ltv-v3 --offline -- -C link-arg=-mwindows` qua. Gói `dist\PhongQuay-LTV-v3.1.0.exe` và `.zip` tạo mới, ZIP một EXE có SHA-256 khớp bản chạy. GUI mở có tiêu đề v3.1.0, phản hồi và đóng bình thường bằng CloseMainWindow sau khi khởi tạo xong. Không khẳng định các nút/hộp thoại đã nghiệm thu thao tác thật.
