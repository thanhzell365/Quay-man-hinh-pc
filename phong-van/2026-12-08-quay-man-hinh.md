# Ứng dụng quay cuộc họp: ghi chép phỏng vấn
Ngày: 2026-12-08 · Mục tiêu: chốt yêu cầu để lập kế hoạch ứng dụng quay Meet và Zoom.
Trạng thái: đang làm

## Tóm tắt các quyết định
- Chạy trên Windows, phân phối dưới dạng một file duy nhất.
- Vấn đề hiện tại: ứng dụng quay hay treo hoặc mất âm thanh giữa cuộc họp.
- Đã xác nhận ngôn ngữ Rust. Người dùng muốn demo giao diện phong cách hiện đại.
- Người dùng được chọn nguồn âm cho từng lần quay: tiếng cuộc họp, micro hoặc cả hai.
- Với cuộc họp, mặc định thu tiếng Zoom/Meet; người dùng có thể đổi sang toàn bộ âm thanh máy tính.
- Ứng dụng cũng cần quay màn hình để làm video hướng dẫn.
- Video hướng dẫn hỗ trợ cả ba phạm vi: toàn màn hình, một cửa sổ hoặc vùng kéo chọn.

## Các câu hỏi
### Câu 1 · Nguồn âm thanh
- Hỏi: Bản ghi cần tiếng người khác trong cuộc họp, tiếng micro của bạn, hay cả hai?
- Đã chốt: “tuỳ chọn do người dùng lựa chọn.”

### Câu 2 · Phạm vi thu tiếng
- Hỏi: Khi thu tiếng cuộc họp, bạn cần thu riêng Zoom/trình duyệt hay thu toàn bộ âm thanh máy tính?
- Đã chốt: “cho người dung chọn, mặc định thu từ zoom meet”.

### Câu 3 · Khung hình cho video hướng dẫn
- Hỏi: Khi quay hướng dẫn, bạn cần quay toàn màn hình, một cửa sổ, một vùng kéo chọn hay cả ba?
- Đã chốt: hiểu “cả ê” theo ngữ cảnh là “cả ba”.

## Việc còn bỏ ngỏ
- Khả năng tách riêng tiếng tab Meet cần kiểm chứng trên trình duyệt và phiên bản Windows đích.
