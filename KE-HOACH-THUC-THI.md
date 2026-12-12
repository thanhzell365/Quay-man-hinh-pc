# Bàn giao: ứng dụng quay cuộc họp và video hướng dẫn trên Windows

**Mục tiêu:** người dùng mở một file `.exe`, chọn hình và tiếng, quay một buổi họp dài và nhận được video phát được. Nếu micro bị rút, phần hình và nguồn tiếng còn lại vẫn tiếp tục. Nếu chương trình bị dừng đột ngột, người dùng lấy lại được phần đã ghi hoàn chỉnh.

## 1. Điểm bắt đầu và phạm vi

- Thư mục: `E:\Codex-Thanh\Quay-man-hinh-pc`. `demo.html` là mẫu giao diện đã cho người dùng xem; `demo.rs` chỉ xuất HTML và mở trình duyệt. `QuayManHinh-Demo.exe` **không có bộ ghi**. Giữ cả ba làm đối chiếu. Quyết định của người dùng nằm trong `phong-van/2026-12-08-quay-man-hinh.md` và được cập nhật ở đây: ngôn ngữ đã chốt là **Rust**.
- Hai chế độ: **Cuộc họp** và **Hướng dẫn**. Cả hai hỗ trợ chọn màn hình, cửa sổ hoặc kéo chọn vùng. Cho bật/tắt micro và tiếng máy độc lập, kể cả tắt cả hai. Khi bật tiếng máy, nguồn là ứng dụng họp hoặc toàn bộ tiếng máy; mặc định cuộc họp là Zoom/Meet. Khi làm hướng dẫn, cho chọn hiện con trỏ.
- Giao diện tiếng Việt theo demo: nền sáng, khung xem trước bên trái, thiết lập bên phải, trạng thái và nút quay ở dưới. Bản thật phải hiển thị hình xem trước và mức âm đo được, không dùng minh họa để báo “đang thu”.
- **Mặc định kỹ thuật đề xuất, chưa phải yêu cầu cố định:** Windows x64, kiểm tra bản dựng Windows và khả năng API lúc chạy; 1080p tối đa, 30 fps, MP4 H.264 + AAC, lưu theo thư mục người dùng chọn. Không cần tài khoản, Internet hay quyền quản trị khi chạy. Webcam, chỉnh sửa video và tải lên mạng nằm ngoài bản đầu.
- Một file để **phân phối**; video, cấu hình và dữ liệu phục hồi được ghi riêng. Không yêu cầu người dùng cài Rust, FFmpeg, codec bên thứ ba hoặc tải runtime ở lần mở đầu. Không đóng gói demo dưới tên sản phẩm rồi coi là đã hoàn thành.

## 2. Kiến trúc đề xuất

| Thành phần | Trách nhiệm |
|---|---|
| `src/main.rs`, `ui/` | Giao diện native Rust (đề xuất `egui/eframe`), nhúng tài nguyên lúc biên dịch. Liệt kê màn hình, cửa sổ, endpoint micro và nguồn tiếng; cho chọn thư mục lưu. |
| `capture/` | Windows Graphics Capture cho màn hình/cửa sổ. Vùng chọn: lớp phủ kéo thả trên màn hình đã chọn, chuyển tọa độ theo DPI sang pixel thật rồi cắt khung. Không thu chính lớp phủ. |
| `audio/` | WASAPI cho micro, loopback endpoint cho toàn máy, process loopback cho ứng dụng nếu Windows hỗ trợ. Hai đầu vào độc lập; chuẩn hóa mẫu, trộn, giới hạn biên độ. |
| `recording/` | Điều phối trạng thái, đồng hồ, hàng đợi giới hạn, phát hiện nguồn ngừng gửi dữ liệu, mã hóa bằng Media Foundation. Không để giao diện chờ đọc thiết bị hay ghi đĩa. |
| `storage/` | Mỗi phiên có thư mục riêng, danh sách đoạn hoàn tất, trạng thái ghép, xuất MP4 và phục hồi. Không ghi đè video cũ. |

**Luồng phiên:** Sẵn sàng → Đang chuẩn bị → Đang quay → Đang hoàn tất → Đã lưu. “Mất micro” là trạng thái của nguồn, không phải lệnh dừng cả phiên. Chỉ báo “Đã lưu” sau khi đóng file thành công. Khóa lệnh bắt đầu lần hai; khi đóng cửa sổ đang quay, cho chọn quay tiếp hoặc dừng và lưu.

## 3. Các mốc thực hiện và điều kiện qua mốc

### M0 — Kiểm tra tính khả thi trên máy đích

1. Ghi lại Windows edition/build, GPU, thiết bị âm thanh, phiên bản Rust và khả năng dùng WGC, process loopback, bộ mã hóa H.264/AAC. Nếu tạo dự án mới, đặt `Cargo.toml`, `src/` cạnh demo. Kiểm tra thư viện sẵn có; hỏi trước khi cần cài thêm công cụ, gói hoặc đổi cấu hình máy.
2. Làm lát cắt tối thiểu: thu 60 giây một màn hình + tiếng máy, mã hóa **hai đoạn liên tiếp**, ghép ra MP4 và phát thử bằng trình phát Windows. Chứng minh cách ghép khả thi trước khi xây UI. Đo thời gian khởi động encoder và khoảng hụt tại ranh giới đoạn.
3. Thử cô lập tiếng: Zoom đang phát tiếng đồng thời với một ứng dụng khác; sau đó Meet đang phát tiếng đồng thời với một tab khác trong cùng trình duyệt. Ghi rõ cái gì lọt vào bản ghi. Process loopback theo cây tiến trình **không đồng nghĩa** với thu riêng một tab. Kiểm tra cả Zoom bản desktop và Meet trong trình duyệt người dùng đang dùng.
4. **Cổng quyết định:** nếu chỉ cô lập được Chrome/Edge, giao diện phải ghi “Tiếng trình duyệt … (có thể gồm tab khác)”. Nếu không hỗ trợ thu theo ứng dụng, báo lý do, cho chủ động chọn toàn bộ âm thanh hoặc quay không có tiếng máy; không tự chuyển nguồn. Nếu cần bảo đảm chỉ thu riêng tab Meet, báo lại trước khi đổi kiến trúc hoặc đề nghị tiện ích trình duyệt.

### M1 — Thu hình, chọn đúng nội dung

- Liệt kê đúng màn hình/cửa sổ, xem trước trước khi quay. Với vùng kéo chọn, hỗ trợ kéo ngược, hủy bằng Esc, màn hình phụ có tọa độ âm và DPI khác; bản đầu giới hạn một vùng trong một màn hình, thể hiện giới hạn trên lớp phủ.
- Giữ đúng tỉ lệ, chuẩn hóa kích thước đầu ra hợp lệ cho encoder; cố định kích thước video trong suốt phiên kể cả khi đổi kích thước cửa sổ. Khi cửa sổ bị đóng, thu nhỏ hoặc màn hình ngắt kết nối, hiển thị trạng thái thực, cho dừng và lưu phần đã ghi.
- **Đạt khi:** quay được ba clip tương ứng ba phạm vi; vùng không lộ nội dung ngoài biên; thử bật/tắt con trỏ trên bản Windows hỗ trợ và báo rõ khi không hỗ trợ.

### M2 — Thu tiếng, không mất âm thầm

- Cho thử micro và tiếng máy riêng trước khi ghi, hiện đúng tên thiết bị/ứng dụng đang thu. Giữ hình và tiếng theo cùng đồng hồ đơn điệu; dùng timestamp mẫu để căn thời gian, resample về định dạng chung, bù phần thiếu bằng im lặng cho riêng nguồn bị mất. Không suy ra thiết bị hỏng chỉ vì người họp đang im lặng.
- Theo dõi lỗi thiết bị, đổi endpoint mặc định, tiến trình Zoom đóng/mở lại và thay đổi PID. Khi mất thiết bị: cảnh báo dễ thấy, tiếp tục các nguồn còn lại, thử nối lại đúng nguồn với khoảng chờ tăng có giới hạn. Nếu có nhiều nguồn khả dĩ, cho người dùng chọn thay vì tự thu nhầm. Hàng đợi hữu hạn; khi quá tải, ưu tiên tính liên tục của âm thanh, bỏ khung hình trễ có thống kê.
- **Đạt khi:** thử bốn tổ hợp tiếng máy/micro; rút micro, đổi tai nghe, phát âm kiểm tra sau khi nối lại; nghe được tín hiệu đó và tiếng nguồn còn lại. Cảnh báo không xuất hiện khi nguồn chỉ đang im lặng bình thường.

### M3 — Ghi bền và phục hồi

- Đề xuất đoạn dài 10 giây. Dùng đoạn có thể giải mã độc lập, bắt đầu bằng khung khóa; duy trì thông số codec nhất quán. Ghi đoạn đang mở vào tên tạm, đóng và kiểm tra rồi đổi tên; sau đó cập nhật danh sách đoạn bằng ghi tạm + thay thế. Khi khởi động lại, đối chiếu danh sách với file thật để nhận cả đoạn đã đóng nhưng chưa kịp ghi danh sách.
- Ghép bằng cách đọc các mẫu đã mã hóa, đặt lại timestamp liên tục và ghi container đầu ra; **không nối byte các file MP4**. Xuất ra file tạm ở thư mục đích, xác minh track/thời lượng rồi mới đổi tên hoàn tất. Nếu chiến lược dùng API hệ thống không vượt bài thử M0, báo phương án và chi phí trước khi thêm dependency.
- Kiểm tra dung lượng cả nơi lưu đoạn và nơi xuất (có lúc cần chỗ cho cả hai). Nếu hết chỗ, bị từ chối ghi, lỗi encoder hoặc người dùng hủy ghép: giữ các đoạn đã đóng, báo rõ đường dẫn, cho thử xuất lại sang nơi khác. Chỉ dọn file tạm do chính ứng dụng tạo sau khi kết quả đã xác minh; không tự xóa phiên chưa cứu được. Ngăn hai tiến trình đồng thời sửa cùng một phiên.
- **Đạt khi:** kết thúc tiến trình lúc đang ghi và lúc đang ghép; mở lại, xuất được các đoạn hoàn chỉnh đúng thứ tự; thử lại hai lần không nhân đôi đoạn, không ghi đè bản trước. Mục tiêu khi kết thúc tiến trình bất ngờ: mất tối đa đoạn đang mở; đo và báo kết quả thực, không cam kết cho trường hợp ổ đĩa hỏng.

### M4 — Nối giao diện và đóng gói

- Nối thiết lập trong demo với nguồn thật. Hiển thị thời gian thực ghi, trạng thái từng nguồn và thư mục đích. Trong lúc ghi, khóa những thay đổi chưa hỗ trợ; nút Dừng luôn thao tác được. Khi chuyển sang ngừng thu để ghép, ghi rõ “Đang lưu”, không để người dùng tưởng ứng dụng treo.
- Build release cho Windows x64; nhúng icon/font nếu có. Thử chép **duy nhất file `.exe`** sang máy Windows sạch hoặc máy ảo, chạy offline bằng tài khoản thường. Kiểm tra DLL/runtime, khả năng lưu vào thư mục có dấu và trường hợp Windows thiếu thành phần media. Nếu thiếu, báo rõ phiên bản được hỗ trợ, không tự cài hoặc tải bổ sung.
- **Đạt khi:** từ file `.exe` duy nhất, người dùng tự chọn nguồn → quay → dừng → mở video → phục hồi được phiên bị ngắt. Giữ tên bản demo khác tên sản phẩm.

## 4. Nghiệm thu trước khi giao

| Bài thử | Tiêu chí đề xuất |
|---|---|
| Họp dài | Quay Zoom và Meet trong điều kiện dùng thật; ít nhất một phiên 2 giờ hoặc dài bằng buổi họp thường gặp nếu dài hơn. Ghi cấu hình máy, bộ nhớ đầu/giữa/cuối, số khung bỏ, số lần nối lại. Không treo, không mất tiếng không có cảnh báo. |
| Lệch hình–tiếng | Phát nội dung thử có nháy hình và tiếng gõ đồng thời ở đầu, giữa, cuối; kiểm tra cả hai phía ranh giới đoạn. Mục tiêu lệch ≤150 ms, không có khoảng mất tiếng lặp lại lúc chuyển đoạn. |
| Video hướng dẫn | Kiểm tra toàn màn hình khi chuyển ứng dụng, cửa sổ khi đổi kích thước, vùng chọn trên màn hình phụ DPI khác. Xem video xuất ra, không chỉ xem preview. |
| Sự cố | Thử rút micro/tai nghe, đổi thiết bị mặc định, đóng nguồn, khóa/mở máy, hết chỗ và kill tiến trình trong thư mục thử. Không chủ ý làm đầy ổ hệ thống hoặc thử trên bản họp thật. |
| Tự động hóa | Unit test cho chuyển trạng thái, đổi tọa độ DPI, timestamp/mất mẫu, phục hồi đoạn bị thiếu hoặc chưa vào danh sách. `cargo fmt --check`, `cargo check`, `cargo test`, `cargo build --release`. Test cần phần cứng hoặc cuộc họp mà môi trường không làm được phải ghi “chưa kiểm tra”. |

## 5. Cách bàn giao qua nhiều phiên

Thực hiện theo M0 → M4. Mỗi mốc ghi ngắn vào `TIEN-DO.md`: đã làm, file thay đổi, lệnh và kết quả kiểm tra, điều chưa kiểm chứng, điểm bắt đầu mốc sau. Không báo hoàn tất dựa riêng vào build thành công. Khi bàn giao cuối: đường dẫn `.exe`, Windows đã thử, kết quả quay dài/phục hồi và giới hạn thực tế của tiếng Meet. Không commit/push hoặc đổi cấu hình hệ thống nếu chưa được yêu cầu.
