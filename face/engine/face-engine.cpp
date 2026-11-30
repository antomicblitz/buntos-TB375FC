// SPDX-FileCopyrightText: 2026 buntOS contributors
// SPDX-License-Identifier: GPL-3.0-or-later
//
// buntos-face-engine: 얼굴 확인 서비스(face/faced)가 자식 프로세스로 띄우는 얼굴 인식 엔진 (ADR-016 2단계).
//
// libcamera로 프레임을 받아 OpenCV의 YuNet(FaceDetectorYN)으로 얼굴을 찾고 SFace(FaceRecognizerSF)로 특징을 뽑는다.
// 등록한 얼굴과 견주는 일과 규칙은 서비스가 한다. 엔진은 등록한 얼굴을 모르고, 프레임과 얼굴 사진을 어디에도 남기지
// 않는다. 서비스는 이 프로세스를 언제든 끝낼 수 있다(표준 입력을 닫거나 stop을 보내거나 시그널).
//
// 명령 (자세한 것은 face/engine/README.md):
//   cameras                     libcamera가 아는 카메라를 한 줄에 하나씩 낸다
//   stream --models DIR [...]   카메라를 켜고 프레임마다 가장 큰 얼굴 하나의 자리, 고개 방향, 특징을 낸다
//   selftest --models DIR       모델을 읽고 지어낸 입력으로 두 단계를 돌린다(카메라를 쓰지 않는다)
//
// 표준 출력은 서비스와의 통로라 한 줄에 JSON 사건 하나만 낸다(미리 보기 사건만 그 줄 바로 뒤에 화소를 붙인다). 다른
// 알림은 표준 오류로 낸다. 표준 입력으로 run(프레임을 본다), idle(얼굴 찾기를 쉰다), preview on [flip], preview off,
// stop을 받는다. 입력이 닫히면 멈춘다.
//
// 1단계 시험 도구(face/probe)의 카메라와 모델 코드를 바탕으로 했다. 어두운 프레임을 재는 방식(밝기에서 가장 어두운
// 1/8에 든 화소의 비율)은 Howdy(MIT)의 생각을 따랐다.

#include <algorithm>
#include <atomic>
#include <cerrno>
#include <chrono>
#include <cmath>
#include <condition_variable>
#include <csignal>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <deque>
#include <map>
#include <memory>
#include <mutex>
#include <string>
#include <thread>
#include <utility>
#include <vector>

#include <linux/dma-buf.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <unistd.h>

#include <libcamera/libcamera.h>

#include <opencv2/core.hpp>
#include <opencv2/core/utility.hpp>
#include <opencv2/imgproc.hpp>
#include <opencv2/objdetect/face.hpp>

namespace {

using Clock = std::chrono::steady_clock;

const char *const kVersion = "0.1.0";
const char *const kDetectorModel = "face_detection_yunet_2023mar.onnx";
const char *const kRecognizerModel = "face_recognition_sface_2021dec.onnx";
constexpr int kFeatureDim = 128;
// 프레임이 이만큼 오지 않으면 멈춘다
constexpr double kFrameTimeoutMs = 3000;

std::atomic<bool> g_stop{false};
// 참이면 얼굴을 찾지 않는다(등록의 쉼). 카메라는 켠 채로 두고, 미리 보기를 켰으면 그것만 낸다
std::atomic<bool> g_idle{false};
// 등록하는 동안 등록 원에 보일 미리 보기를 낸다. flip이면 거울처럼 좌우를 뒤집는다
std::atomic<bool> g_preview{false};
std::atomic<bool> g_preview_flip{false};
// 미리 보기의 한 변(화소)과 가장 짧은 간격(ms, 초당 15장)
constexpr int kPreviewSize = 256;
constexpr double kPreviewEveryMs = 66;
Clock::time_point g_t0;

double ms_since(Clock::time_point t)
{
	return std::chrono::duration<double, std::milli>(Clock::now() - t).count();
}

void on_signal(int)
{
	g_stop = true;
}

// 한 줄짜리 JSON 사건. 표준 출력에 쓰지 못하면(서비스가 끝났다) 멈춘다
class Json
{
public:
	explicit Json(const char *event)
	{
		s_ = "{\"event\":";
		quote(event);
	}

	Json &text(const char *k, const std::string &v)
	{
		key(k);
		quote(v);
		return *this;
	}

	Json &num(const char *k, double v)
	{
		key(k);
		char b[32];
		snprintf(b, sizeof(b), "%.6g", std::isfinite(v) ? v : 0.0);
		s_ += b;
		return *this;
	}

	Json &integer(const char *k, long long v)
	{
		key(k);
		s_ += std::to_string(v);
		return *this;
	}

	Json &boolean(const char *k, bool v)
	{
		key(k);
		s_ += v ? "true" : "false";
		return *this;
	}

	// 이미 JSON인 값
	Json &raw(const char *k, const std::string &v)
	{
		key(k);
		s_ += v;
		return *this;
	}

	void emit()
	{
		s_ += "}\n";
		if (fwrite(s_.data(), 1, s_.size(), stdout) != s_.size() || fflush(stdout))
			g_stop = true;
	}

private:
	void key(const char *k)
	{
		s_ += ',';
		quote(k);
		s_ += ':';
	}

	void quote(const std::string &v)
	{
		s_ += '"';
		for (const char c : v) {
			switch (c) {
			case '"':
				s_ += "\\\"";
				break;
			case '\\':
				s_ += "\\\\";
				break;
			case '\n':
				s_ += "\\n";
				break;
			case '\t':
				s_ += "\\t";
				break;
			default:
				if (static_cast<unsigned char>(c) < 0x20) {
					char b[8];
					snprintf(b, sizeof(b), "\\u%04x", static_cast<unsigned int>(static_cast<unsigned char>(c)));
					s_ += b;
				} else {
					s_ += c;
				}
			}
		}
		s_ += '"';
	}

	std::string s_;
};

void error(const std::string &what, const std::string &message)
{
	Json("error").text("what", what).text("message", message).emit();
}

struct Options {
	std::string cmd;
	std::string models;
	std::string camera;
	int width = 1632;
	int height = 1224;
	int detect_width = 640;
	// OpenCV의 스레드 수(-1은 OpenCV의 기본값). TB375FC에서 8개보다 2개일 때 얼굴 찾기가 빠르고 CPU를 덜 썼다(1단계)
	int threads = 2;
	// 프레임을 시계 방향으로 돌릴 각도. -1이면 얼굴이 서는 방향을 찾는다
	int rotate = -1;
	// 특징을 뽑는 가장 작은 얼굴 너비(얼굴 찾기에 넣는 프레임의 화소)
	int min_face = 80;
	double score = 0.9;
	double nms = 0.3;
	bool clahe = false;
};

void usage()
{
	fprintf(stderr,
		"usage: buntos-face-engine cameras\n"
		"       buntos-face-engine stream --models DIR [options]\n"
		"       buntos-face-engine selftest --models DIR\n"
		"options: --camera ID --size WxH --detect-width N --threads N --rotate auto|0|90|180|270\n"
		"         --min-face PX --score S --clahe\n"
		"stdout carries one JSON event per line; stdin takes run, idle and stop\n");
}

bool parse(int argc, char **argv, Options &o)
{
	if (argc < 2)
		return false;
	o.cmd = argv[1];
	for (int i = 2; i < argc; i++) {
		const std::string a = argv[i];
		auto value = [&]() -> const char * {
			if (i + 1 >= argc) {
				fprintf(stderr, "%s needs a value\n", a.c_str());
				exit(1);
			}
			return argv[++i];
		};
		if (a == "--models") {
			o.models = value();
		} else if (a == "--camera") {
			o.camera = value();
		} else if (a == "--clahe") {
			o.clahe = true;
		} else if (a == "--detect-width") {
			o.detect_width = atoi(value());
		} else if (a == "--threads") {
			o.threads = atoi(value());
		} else if (a == "--min-face") {
			o.min_face = atoi(value());
		} else if (a == "--score") {
			o.score = atof(value());
		} else if (a == "--rotate") {
			const std::string v = value();
			o.rotate = v == "auto" ? -1 : atoi(v.c_str());
		} else if (a == "--size") {
			if (sscanf(value(), "%dx%d", &o.width, &o.height) != 2)
				return false;
		} else {
			fprintf(stderr, "unknown option %s\n", a.c_str());
			return false;
		}
	}
	if ((o.cmd == "stream" || o.cmd == "selftest") && o.models.empty()) {
		fprintf(stderr, "--models is required\n");
		return false;
	}
	if ((o.rotate != -1 && (o.rotate % 90 || o.rotate < 0 || o.rotate > 270)) || o.detect_width < 64 ||
	    o.width < 64 || o.height < 64 || o.min_face < 1) {
		fprintf(stderr, "bad option value\n");
		return false;
	}
	return true;
}

// 얼굴 찾기(YuNet)와 특징 뽑기(SFace)
struct Models {
	cv::Ptr<cv::FaceDetectorYN> detector;
	cv::Ptr<cv::FaceRecognizerSF> recognizer;
	cv::Size input;
	std::string error;
	double load_ms = 0;
	double warm_ms = 0;

	// 얼굴이 아닌 무작위 화소에 지어낸 얼굴 상자 (맞춰 자르기와 특징 뽑기를 돌려 본다)
	static cv::Mat synthetic_box()
	{
		return (cv::Mat_<float>(1, 15) << 200, 120, 240, 240, 270, 200, 370, 200, 320, 250, 280, 300, 360,
			300, 0.99f);
	}

	static cv::Mat noise()
	{
		cv::Mat m(480, 640, CV_8UC3);
		cv::RNG rng(20261130);
		rng.fill(m, cv::RNG::UNIFORM, 0, 256);
		return m;
	}

	bool load(const Options &o)
	{
		try {
			auto t = Clock::now();
			detector = cv::FaceDetectorYN::create(o.models + "/" + kDetectorModel, "", cv::Size(320, 320),
							      static_cast<float>(o.score), static_cast<float>(o.nms), 5000);
			recognizer = cv::FaceRecognizerSF::create(o.models + "/" + kRecognizerModel, "");
			if (!detector || !recognizer) {
				error = "the models did not load";
				return false;
			}
			load_ms = ms_since(t);
			// 첫 추론은 층을 준비하느라 몇 배 느리다(1단계: 특징 46~90 ms, 그 뒤 18 ms). 카메라가 켜지는 동안
			// 한 번씩 돌려 둔다
			t = Clock::now();
			detect(cv::Mat(o.detect_width * 3 / 4, o.detect_width, CV_8UC3, cv::Scalar::all(0)));
			feature(noise(), synthetic_box());
			warm_ms = ms_since(t);
		} catch (const cv::Exception &e) {
			error = e.what();
			return false;
		}
		return true;
	}

	// 한 줄에 얼굴 하나: x, y, 너비, 높이, 눈·코·입꼬리 다섯 점, 점수
	cv::Mat detect(const cv::Mat &bgr)
	{
		if (bgr.size() != input) {
			detector->setInputSize(bgr.size());
			input = bgr.size();
		}
		cv::Mat faces;
		detector->detect(bgr, faces);
		return faces;
	}

	cv::Mat feature(const cv::Mat &bgr, const cv::Mat &face)
	{
		cv::Mat aligned, f;
		recognizer->alignCrop(bgr, face, aligned);
		recognizer->feature(aligned, f);
		return f.clone();
	}
};

int largest_face(const cv::Mat &faces)
{
	int best = -1;
	float area = 0;
	for (int i = 0; i < faces.rows; i++) {
		const float a = faces.at<float>(i, 2) * faces.at<float>(i, 3);
		if (a > area) {
			area = a;
			best = i;
		}
	}
	return best;
}

// 고개 방향의 재료. 눈 선을 따라 코끝이 두 눈의 가운데에서 비킨 정도(r, 두 눈 사이로 나눈다)와, 눈 선에서 입 선까지
// 가는 길에서 코끝이 있는 자리(s, 0은 눈 선, 1은 입 선)다. 고개를 기울여도(roll) 얼굴의 축을 따라 잰다. 각도로 바꾸는
// 것은 서비스가 정면에서 잰 값을 기준으로 한다
void pose(const cv::Mat &faces, int i, double &r, double &s)
{
	auto at = [&](int k) {
		return cv::Point2d(faces.at<float>(i, k), faces.at<float>(i, k + 1));
	};
	const cv::Point2d right_eye = at(4), left_eye = at(6), nose = at(8), right_mouth = at(10), left_mouth = at(12);
	const cv::Point2d eyes = (right_eye + left_eye) * 0.5;
	const cv::Point2d mouth = (right_mouth + left_mouth) * 0.5;
	cv::Point2d u = left_eye - right_eye;
	const double between = std::hypot(u.x, u.y);
	r = s = 0;
	if (between < 1)
		return;
	u *= 1.0 / between;
	cv::Point2d v(-u.y, u.x);
	if ((mouth - eyes).dot(v) < 0)
		v = -v;
	const cv::Point2d n = nose - eyes;
	r = n.dot(u) / between;
	const double down = (mouth - eyes).dot(v);
	if (down > 1)
		s = n.dot(v) / down;
}

// 받은 버퍼의 메모리 배치
enum class Layout { Unsupported, Bgr, Rgb, Bgrx, Rgbx, Yuyv, Nv12, Nv21 };

Layout layout_of(const libcamera::PixelFormat &f)
{
	namespace fmt = libcamera::formats;
	// DRM 형식 이름은 작은 끝 기준이라 RGB888은 메모리에서 B, G, R 차례다
	if (f == fmt::RGB888)
		return Layout::Bgr;
	if (f == fmt::BGR888)
		return Layout::Rgb;
	if (f == fmt::XRGB8888 || f == fmt::ARGB8888)
		return Layout::Bgrx;
	if (f == fmt::XBGR8888 || f == fmt::ABGR8888)
		return Layout::Rgbx;
	if (f == fmt::YUYV)
		return Layout::Yuyv;
	if (f == fmt::NV12)
		return Layout::Nv12;
	if (f == fmt::NV21)
		return Layout::Nv21;
	return Layout::Unsupported;
}

const char *location_name(const libcamera::ControlList &properties)
{
	const auto location = properties.get(libcamera::properties::Location);
	if (!location)
		return "unknown";
	switch (*location) {
	case libcamera::properties::CameraLocationFront:
		return "front";
	case libcamera::properties::CameraLocationBack:
		return "back";
	case libcamera::properties::CameraLocationExternal:
		return "external";
	default:
		return "unknown";
	}
}

// libcamera 카메라 하나의 스트림 하나
class Source
{
public:
	~Source() { close(); }

	// 실패하면 what(사건의 종류)과 message를 둔다
	bool open(const Options &o, libcamera::CameraManager &manager)
	{
		const auto t = Clock::now();
		if (manager.cameras().empty())
			return fail("no-camera", "libcamera found no camera");
		camera_ = o.camera.empty() ? preferred(manager) : manager.get(o.camera);
		if (!camera_)
			return fail("no-camera", "camera " + o.camera + " was not found");
		id = camera_->id();
		if (const auto m = camera_->properties().get(libcamera::properties::Model))
			model = *m;
		if (camera_->acquire())
			return fail("busy", "the camera is in use");
		acquired_ = true;

		config_ = camera_->generateConfiguration({ libcamera::StreamRole::Viewfinder });
		if (!config_ || config_->empty())
			return fail("configure", "no stream configuration");
		libcamera::StreamConfiguration &sc = config_->at(0);
		sc.size = libcamera::Size(static_cast<unsigned int>(o.width), static_cast<unsigned int>(o.height));
		sc.pixelFormat = libcamera::formats::RGB888;
		sc.bufferCount = 4;
		if (config_->validate() == libcamera::CameraConfiguration::Invalid)
			return fail("configure", "the stream configuration is invalid");
		if (layout_of(sc.pixelFormat) == Layout::Unsupported) {
			// 카메라가 내는 형식 가운데 다룰 수 있는 것을 고른다
			for (const libcamera::PixelFormat &f : sc.formats().pixelformats()) {
				if (layout_of(f) != Layout::Unsupported) {
					sc.pixelFormat = f;
					break;
				}
			}
			if (config_->validate() == libcamera::CameraConfiguration::Invalid ||
			    layout_of(sc.pixelFormat) == Layout::Unsupported)
				return fail("format", "no supported output format (" + sc.pixelFormat.toString() + ")");
		}
		if (camera_->configure(config_.get()))
			return fail("configure", "configure failed");
		format = sc.pixelFormat;
		layout = layout_of(format);
		width = sc.size.width;
		height = sc.size.height;
		stride = sc.stride;
		stream_ = sc.stream();

		allocator_ = std::make_unique<libcamera::FrameBufferAllocator>(camera_);
		if (allocator_->allocate(stream_) < 0)
			return fail("buffers", "buffer allocation failed");
		for (const std::unique_ptr<libcamera::FrameBuffer> &b : allocator_->buffers(stream_)) {
			if (!map(b.get()))
				return fail("buffers", std::string("mmap failed: ") + strerror(errno));
			std::unique_ptr<libcamera::Request> r = camera_->createRequest();
			if (!r || r->addBuffer(stream_, b.get()))
				return fail("buffers", "request setup failed");
			requests_.push_back(std::move(r));
		}
		camera_->requestCompleted.connect(this, &Source::completed);
		connected_ = true;
		open_ms = ms_since(t);
		return true;
	}

	bool start()
	{
		const auto t = Clock::now();
		if (camera_->start())
			return fail("start", "the camera did not start");
		started_ = true;
		for (const std::unique_ptr<libcamera::Request> &r : requests_) {
			if (camera_->queueRequest(r.get()))
				return fail("start", "queueing a request failed");
		}
		start_ms = ms_since(t);
		return true;
	}

	// 끝난 요청 가운데 가장 새것을 낸다. 더 오래된 것은 곧바로 다시 넣는다(엔진이 프레임보다 느려도 늘 최근 프레임을
	// 본다). 시간이 다 되거나 멈추라는 신호가 오면 nullptr
	libcamera::Request *newest(int timeout_ms, unsigned int &skipped)
	{
		std::vector<libcamera::Request *> old;
		libcamera::Request *r = nullptr;
		{
			std::unique_lock<std::mutex> lock(mutex_);
			const auto deadline = Clock::now() + std::chrono::milliseconds(timeout_ms);
			while (done_.empty()) {
				if (g_stop || Clock::now() >= deadline)
					return nullptr;
				cond_.wait_for(lock, std::chrono::milliseconds(50));
			}
			r = done_.back();
			old.assign(done_.begin(), done_.end() - 1);
			done_.clear();
		}
		for (libcamera::Request *o : old) {
			if (o->status() == libcamera::Request::RequestComplete)
				skipped++;
			requeue(o);
		}
		return r;
	}

	void requeue(libcamera::Request *r)
	{
		if (!started_ || r->status() == libcamera::Request::RequestCancelled)
			return;
		r->reuse(libcamera::Request::ReuseBuffers);
		camera_->queueRequest(r);
	}

	// GPU가 쓴 버퍼를 CPU로 읽기 전후에 캐시를 맞춘다. 평면의 시작 주소를 낸다
	const std::vector<const uint8_t *> &begin_read(const libcamera::FrameBuffer *b)
	{
		const Mapping &m = maps_.at(b);
		sync(m, DMA_BUF_SYNC_START);
		return m.planes;
	}

	void end_read(const libcamera::FrameBuffer *b) { sync(maps_.at(b), DMA_BUF_SYNC_END); }

	void close()
	{
		if (started_) {
			camera_->stop();
			started_ = false;
		}
		if (connected_) {
			camera_->requestCompleted.disconnect(this);
			connected_ = false;
		}
		{
			std::lock_guard<std::mutex> lock(mutex_);
			done_.clear();
		}
		requests_.clear();
		for (const auto &[addr, length] : mmaps_)
			munmap(addr, length);
		mmaps_.clear();
		maps_.clear();
		if (allocator_ && stream_)
			allocator_->free(stream_);
		allocator_.reset();
		config_.reset();
		if (acquired_) {
			camera_->release();
			acquired_ = false;
		}
		camera_.reset();
	}

	std::string id;
	std::string model;
	std::string what;
	std::string message;
	libcamera::PixelFormat format;
	Layout layout = Layout::Unsupported;
	unsigned int width = 0;
	unsigned int height = 0;
	unsigned int stride = 0;
	double open_ms = 0;
	double start_ms = 0;

private:
	struct Mapping {
		std::vector<const uint8_t *> planes;
		std::vector<int> fds;
	};

	bool fail(const std::string &w, const std::string &m)
	{
		what = w;
		message = m;
		return false;
	}

	// 앞 카메라를 먼저 고른다(얼굴 인식은 사람이 화면을 볼 때 한다)
	static std::shared_ptr<libcamera::Camera> preferred(libcamera::CameraManager &manager)
	{
		for (const std::shared_ptr<libcamera::Camera> &c : manager.cameras()) {
			if (!strcmp(location_name(c->properties()), "front"))
				return c;
		}
		return manager.cameras().front();
	}

	// 같은 dma-buf에 평면 여럿이 있을 수 있다. fd마다 한 번, 쓰는 끝까지 잡는다
	bool map(const libcamera::FrameBuffer *b)
	{
		std::map<int, size_t> ends;
		for (const libcamera::FrameBuffer::Plane &p : b->planes()) {
			size_t &end = ends[p.fd.get()];
			end = std::max(end, static_cast<size_t>(p.offset) + p.length);
		}
		Mapping m;
		std::map<int, const uint8_t *> bases;
		for (const auto &[fd, end] : ends) {
			void *addr = mmap(nullptr, end, PROT_READ, MAP_SHARED, fd, 0);
			if (addr == MAP_FAILED)
				return false;
			mmaps_.emplace_back(addr, end);
			bases[fd] = static_cast<const uint8_t *>(addr);
			m.fds.push_back(fd);
		}
		for (const libcamera::FrameBuffer::Plane &p : b->planes())
			m.planes.push_back(bases[p.fd.get()] + p.offset);
		maps_[b] = std::move(m);
		return true;
	}

	static void sync(const Mapping &m, uint64_t when)
	{
		for (const int fd : m.fds) {
			dma_buf_sync s = {};
			s.flags = when | DMA_BUF_SYNC_READ;
			ioctl(fd, DMA_BUF_IOCTL_SYNC, &s);
		}
	}

	// libcamera는 요청이 끝나면 자기 스레드에서 알린다
	void completed(libcamera::Request *r)
	{
		{
			std::lock_guard<std::mutex> lock(mutex_);
			done_.push_back(r);
		}
		cond_.notify_one();
	}

	std::shared_ptr<libcamera::Camera> camera_;
	std::unique_ptr<libcamera::CameraConfiguration> config_;
	std::unique_ptr<libcamera::FrameBufferAllocator> allocator_;
	std::vector<std::unique_ptr<libcamera::Request>> requests_;
	std::map<const libcamera::FrameBuffer *, Mapping> maps_;
	std::vector<std::pair<void *, size_t>> mmaps_;
	libcamera::Stream *stream_ = nullptr;
	std::mutex mutex_;
	std::condition_variable cond_;
	std::deque<libcamera::Request *> done_;
	bool acquired_ = false;
	bool connected_ = false;
	bool started_ = false;
};

// 얼굴 찾기에 넣는 프레임: 줄인 BGR 복사본과 밝기
struct Prepared {
	cv::Mat small;
	double luma = 0; // 평균 밝기(0~255)
	double dark = 0; // 가장 어두운 1/8(0~31)에 든 화소의 비율(%)
};

void prepare(const std::vector<const uint8_t *> &planes, const Source &s, const Options &o, Prepared &f)
{
	const int w = static_cast<int>(s.width);
	const int h = static_cast<int>(s.height);
	const size_t stride = s.stride;
	const int dw = o.detect_width;
	const int dh = static_cast<int>(std::lround(static_cast<double>(h) * dw / w));
	const cv::Size small(dw, dh);
	auto view = [&](int type) {
		return cv::Mat(h, w, type, const_cast<uint8_t *>(planes[0]), stride);
	};
	cv::Mat resized, bgr;
	switch (s.layout) {
	case Layout::Bgr:
		cv::resize(view(CV_8UC3), f.small, small, 0, 0, cv::INTER_AREA);
		break;
	case Layout::Rgb:
		cv::resize(view(CV_8UC3), resized, small, 0, 0, cv::INTER_AREA);
		cv::cvtColor(resized, f.small, cv::COLOR_RGB2BGR);
		break;
	case Layout::Bgrx:
		cv::resize(view(CV_8UC4), resized, small, 0, 0, cv::INTER_AREA);
		cv::cvtColor(resized, f.small, cv::COLOR_BGRA2BGR);
		break;
	case Layout::Rgbx:
		cv::resize(view(CV_8UC4), resized, small, 0, 0, cv::INTER_AREA);
		cv::cvtColor(resized, f.small, cv::COLOR_RGBA2BGR);
		break;
	case Layout::Yuyv:
		cv::cvtColor(view(CV_8UC2), bgr, cv::COLOR_YUV2BGR_YUYV);
		cv::resize(bgr, f.small, small, 0, 0, cv::INTER_AREA);
		break;
	case Layout::Nv12:
	case Layout::Nv21: {
		const uint8_t *chroma = planes.size() > 1 ? planes[1] : planes[0] + stride * static_cast<size_t>(h);
		const cv::Mat y = view(CV_8UC1);
		const cv::Mat uv(h / 2, w / 2, CV_8UC2, const_cast<uint8_t *>(chroma), stride);
		cv::cvtColorTwoPlane(y, uv, bgr,
				     s.layout == Layout::Nv12 ? cv::COLOR_YUV2BGR_NV12 : cv::COLOR_YUV2BGR_NV21);
		cv::resize(bgr, f.small, small, 0, 0, cv::INTER_AREA);
		break;
	}
	case Layout::Unsupported:
		return;
	}

	cv::Mat gray;
	cv::cvtColor(f.small, gray, cv::COLOR_BGR2GRAY);
	f.luma = cv::mean(gray)[0];
	f.dark = 100.0 * cv::countNonZero(gray < 32) / static_cast<double>(gray.total());

	if (o.clahe) {
		cv::Mat ycc;
		std::vector<cv::Mat> channels;
		cv::cvtColor(f.small, ycc, cv::COLOR_BGR2YCrCb);
		cv::split(ycc, channels);
		cv::createCLAHE(2.0, cv::Size(8, 8))->apply(channels[0], channels[0]);
		cv::merge(channels, ycc);
		cv::cvtColor(ycc, f.small, cv::COLOR_YCrCb2BGR);
	}
}

cv::Mat rotated(const cv::Mat &m, int angle)
{
	if (!angle)
		return m;
	cv::Mat r;
	cv::rotate(m, r,
		   angle == 90    ? cv::ROTATE_90_CLOCKWISE
		   : angle == 180 ? cv::ROTATE_180
				  : cv::ROTATE_90_COUNTERCLOCKWISE);
	return r;
}

// 얼굴이 서는 방향을 찾는다. 기기를 세로로 들면 카메라의 프레임도 돌아가고, YuNet은 선 얼굴만 찾는다. 정한 각도가
// 없으면 마지막으로 얼굴을 찾은 방향을 먼저 보고, 거기서 못 찾으면 다른 방향을 프레임마다 하나씩 더 본다
class Rotator
{
public:
	explicit Rotator(int fixed) : fixed_(fixed) {}

	int find(Models &m, const cv::Mat &small, cv::Mat &image, cv::Mat &faces)
	{
		const int first = fixed_ >= 0 ? fixed_ : preferred_;
		image = rotated(small, first);
		faces = m.detect(image);
		if (faces.rows > 0 || fixed_ >= 0)
			return first;
		static const int kOrder[] = { 0, 90, 270, 180 };
		int other;
		do {
			next_ = (next_ + 1) % 4;
			other = kOrder[next_];
		} while (other == first);
		cv::Mat image2 = rotated(small, other);
		cv::Mat faces2 = m.detect(image2);
		if (faces2.rows == 0)
			return first;
		preferred_ = other;
		image = image2;
		faces = faces2;
		return other;
	}

	// 지금 보는 방향 (얼굴을 찾지 않는 동안 미리 보기를 돌린다)
	int current() const { return fixed_ >= 0 ? fixed_ : preferred_; }

private:
	int fixed_;
	int preferred_ = 0;
	int next_ = 0;
};

// 등록 원에 보일 미리 보기: 얼굴을 가운데에 둔 정사각형을 줄인 RGB. 얼굴이 움직여도 화면이 튀지 않게 자리와 크기를
// 천천히 따라간다. 얼굴을 찾기 전에는 프레임의 가운데다. 화소는 서비스에만 가고 어디에도 남기지 않는다
class Preview
{
public:
	void follow(const cv::Mat &faces, int i, const cv::Size &size)
	{
		const double w = faces.at<float>(i, 2), h = faces.at<float>(i, 3);
		const double cx = faces.at<float>(i, 0) + w / 2, cy = faces.at<float>(i, 1) + h / 2;
		const double shortest = std::min(size.width, size.height);
		// 머리와 어깨 위쪽이 원에 들어오게 얼굴 너비의 두 배 남짓
		const double side = std::clamp(2.2 * w, 0.45 * shortest, shortest);
		if (!have_) {
			cx_ = cx;
			cy_ = cy;
			side_ = side;
			have_ = true;
			return;
		}
		constexpr double kFollow = 0.35;
		cx_ += kFollow * (cx - cx_);
		cy_ += kFollow * (cy - cy_);
		side_ += kFollow * (side - side_);
	}

	bool due() const { return g_preview && (!sent_ || ms_since(last_) >= kPreviewEveryMs); }

	// 한 줄 머리 뒤에 화소(RGB, 한 줄에 kPreviewSize × 3바이트)를 붙여 낸다
	void emit(const cv::Mat &image, unsigned int seq)
	{
		const double shortest = std::min(image.cols, image.rows);
		const double side = have_ ? std::min(side_, shortest) : shortest;
		double cx = have_ ? cx_ : image.cols / 2.0, cy = have_ ? cy_ : image.rows / 2.0;
		cx = std::clamp(cx, side / 2, image.cols - side / 2);
		cy = std::clamp(cy, side / 2, image.rows - side / 2);
		const cv::Rect crop(static_cast<int>(std::lround(cx - side / 2)), static_cast<int>(std::lround(cy - side / 2)),
				    static_cast<int>(std::lround(side)), static_cast<int>(std::lround(side)));
		const cv::Rect inside = crop & cv::Rect(0, 0, image.cols, image.rows);
		if (inside.empty())
			return;
		cv::Mat square, rgb;
		cv::resize(image(inside), square, cv::Size(kPreviewSize, kPreviewSize), 0, 0, cv::INTER_AREA);
		if (g_preview_flip)
			cv::flip(square, square, 1);
		cv::cvtColor(square, rgb, cv::COLOR_BGR2RGB);
		const size_t bytes = rgb.total() * rgb.elemSize();
		if (g_stop)
			return;
		// 머리 줄을 냈으면 화소도 반드시 낸다(서비스는 머리 줄 뒤에서 화소를 읽는다)
		Json("preview")
			.integer("seq", seq)
			.integer("width", kPreviewSize)
			.integer("height", kPreviewSize)
			.integer("bytes", static_cast<long long>(bytes))
			.emit();
		if (fwrite(rgb.data, 1, bytes, stdout) != bytes || fflush(stdout))
			g_stop = true;
		sent_ = true;
		last_ = Clock::now();
	}

private:
	bool have_ = false;
	bool sent_ = false;
	double cx_ = 0, cy_ = 0, side_ = 0;
	Clock::time_point last_;
};

std::string face_json(const cv::Mat &faces, int i, const cv::Size &size)
{
	const float x = faces.at<float>(i, 0), y = faces.at<float>(i, 1);
	const float w = faces.at<float>(i, 2), h = faces.at<float>(i, 3);
	double r, s;
	pose(faces, i, r, s);
	char b[256];
	snprintf(b, sizeof(b),
		 "{\"x\":%.4f,\"y\":%.4f,\"w\":%.4f,\"h\":%.4f,\"px\":%.1f,\"score\":%.4f,\"r\":%.4f,\"s\":%.4f}",
		 (x + w / 2) / size.width, (y + h / 2) / size.height, static_cast<double>(w) / size.width,
		 static_cast<double>(h) / size.height, static_cast<double>(w),
		 static_cast<double>(faces.at<float>(i, 14)), r, s);
	return b;
}

std::string feature_json(const cv::Mat &feature)
{
	const cv::Mat row = feature.reshape(1, 1);
	std::string s = "[";
	char b[32];
	for (int i = 0; i < static_cast<int>(row.total()); i++) {
		snprintf(b, sizeof(b), i ? ",%.6g" : "%.6g", static_cast<double>(row.at<float>(0, i)));
		s += b;
	}
	return s + "]";
}

// 서비스의 명령을 읽는다. 입력이 닫히면(서비스가 끝났거나 놓았다) 멈춘다
void read_commands()
{
	std::string line;
	char buf[256];
	for (;;) {
		const ssize_t n = read(STDIN_FILENO, buf, sizeof(buf));
		if (n < 0 && errno == EINTR)
			continue;
		if (n <= 0)
			break;
		for (ssize_t i = 0; i < n; i++) {
			if (buf[i] != '\n') {
				if (line.size() < 64)
					line += buf[i];
				continue;
			}
			if (line == "idle") {
				g_idle = true;
			} else if (line == "run") {
				g_idle = false;
			} else if (line == "preview on" || line == "preview on flip") {
				g_preview_flip = line == "preview on flip";
				g_preview = true;
			} else if (line == "preview off") {
				g_preview = false;
			} else if (line == "stop") {
				g_stop = true;
			}
			line.clear();
		}
	}
	g_stop = true;
}

int run(const Options &o, Source &s, Models &m)
{
	unsigned int frames = 0, skipped = 0, errors = 0;
	auto last = Clock::now();
	Rotator rotator(o.rotate);
	Preview preview;
	int rc = 0;
	while (!g_stop) {
		libcamera::Request *r = s.newest(200, skipped);
		if (!r) {
			if (!g_stop && ms_since(last) > kFrameTimeoutMs) {
				error("stream", "no frame for 3 s");
				rc = 1;
				break;
			}
			continue;
		}
		if (r->status() == libcamera::Request::RequestCancelled)
			continue;
		last = Clock::now();
		const libcamera::FrameBuffer *b = r->buffers().begin()->second;
		const libcamera::FrameMetadata &md = b->metadata();
		if (md.status != libcamera::FrameMetadata::FrameSuccess) {
			errors++;
			s.requeue(r);
			continue;
		}
		if (g_idle && !preview.due()) {
			s.requeue(r);
			continue;
		}
		try {
			Prepared f;
			const std::vector<const uint8_t *> &planes = s.begin_read(b);
			prepare(planes, s, o, f);
			s.end_read(b);
			s.requeue(r);
			if (g_idle) {
				// 얼굴을 찾지 않고 미리 보기만 낸다 (마지막으로 본 얼굴의 자리)
				preview.emit(rotated(f.small, rotator.current()), md.sequence);
				continue;
			}
			frames++;

			cv::Mat image, faces;
			const int angle = rotator.find(m, f.small, image, faces);
			Json j("frame");
			j.integer("seq", md.sequence).num("t", ms_since(g_t0)).num("luma", f.luma).num("dark", f.dark);
			j.integer("rotation", angle).integer("faces", faces.rows);
			const int i = largest_face(faces);
			if (i >= 0) {
				j.raw("face", face_json(faces, i, image.size()));
				if (faces.at<float>(i, 2) >= static_cast<float>(o.min_face))
					j.raw("feature", feature_json(m.feature(image, faces.row(i))));
				preview.follow(faces, i, image.size());
			}
			j.emit();
			if (preview.due())
				preview.emit(image, md.sequence);
		} catch (const cv::Exception &e) {
			error("engine", e.what());
			rc = 1;
			break;
		}
	}
	Json("end").integer("frames", frames).integer("skipped", skipped).integer("errors", errors).emit();
	return rc;
}

int cmd_stream(const Options &o)
{
	// 모델은 카메라가 켜지는 동안 읽는다(카메라를 켜서 첫 프레임까지 약 0.5초 걸린다)
	Models models;
	bool loaded = false;
	std::thread loader([&] { loaded = models.load(o); });
	std::thread(read_commands).detach();

	int rc = 0;
	auto manager = std::make_unique<libcamera::CameraManager>();
	const bool manager_started = !manager->start();
	Source s;
	if (!manager_started) {
		error("camera", "the camera manager did not start");
		rc = 1;
	} else if (!s.open(o, *manager)) {
		error(s.what, s.message);
		rc = 1;
	} else {
		Json("camera")
			.text("id", s.id)
			.text("model", s.model)
			.text("format", s.format.toString())
			.integer("width", s.width)
			.integer("height", s.height)
			.num("open_ms", s.open_ms)
			.emit();
		if (s.start()) {
			Json("started").num("start_ms", s.start_ms).num("t", ms_since(g_t0)).emit();
		} else {
			error(s.what, s.message);
			rc = 1;
		}
	}
	loader.join();
	if (!rc && !loaded) {
		error("models", models.error);
		rc = 1;
	}
	if (!rc) {
		Json("ready").num("models_ms", models.load_ms).num("warm_ms", models.warm_ms).num("t", ms_since(g_t0)).emit();
		rc = run(o, s, models);
	}
	s.close();
	if (manager_started)
		manager->stop();
	manager.reset();
	return rc;
}

int cmd_cameras()
{
	libcamera::CameraManager manager;
	if (manager.start()) {
		error("camera", "the camera manager did not start");
		return 1;
	}
	int count = 0;
	for (const std::shared_ptr<libcamera::Camera> &c : manager.cameras()) {
		Json j("camera");
		j.text("id", c->id());
		const libcamera::ControlList &properties = c->properties();
		if (const auto model = properties.get(libcamera::properties::Model))
			j.text("model", std::string(*model));
		j.text("location", location_name(properties));
		if (const auto rotation = properties.get(libcamera::properties::Rotation))
			j.integer("rotation", *rotation);
		j.emit();
		count++;
	}
	Json("cameras").integer("count", count).emit();
	manager.stop();
	return 0;
}

int cmd_selftest(const Options &o)
{
	Models m;
	if (!m.load(o)) {
		error("models", m.error);
		return 1;
	}
	int found = 0;
	double detect_ms = 0, feature_ms = 0;
	cv::Mat feature;
	try {
		const cv::Mat black(o.detect_width * 3 / 4, o.detect_width, CV_8UC3, cv::Scalar::all(0));
		auto t = Clock::now();
		found = m.detect(black).rows;
		detect_ms = ms_since(t);
		const cv::Mat noise = Models::noise();
		t = Clock::now();
		feature = m.feature(noise, Models::synthetic_box());
		feature_ms = ms_since(t);
	} catch (const cv::Exception &e) {
		error("models", e.what());
		return 1;
	}
	const double self = m.recognizer->match(feature, feature, cv::FaceRecognizerSF::FR_COSINE);
	const bool ok = !found && feature.total() == kFeatureDim && feature.type() == CV_32F && self > 0.999;
	Json("selftest")
		.boolean("ok", ok)
		.num("models_ms", m.load_ms)
		.num("warm_ms", m.warm_ms)
		.num("detect_ms", detect_ms)
		.num("feature_ms", feature_ms)
		.integer("faces_in_black", found)
		.integer("feature_values", static_cast<long long>(feature.total()))
		.emit();
	return ok ? 0 : 1;
}

} // namespace

int main(int argc, char **argv)
{
	g_t0 = Clock::now();
	Options o;
	if (argc == 2 && !strcmp(argv[1], "--version")) {
		printf("buntos-face-engine %s, OpenCV %s\n", kVersion, cv::getVersionString().c_str());
		return 0;
	}
	if (!parse(argc, argv, o)) {
		usage();
		return 1;
	}
	std::signal(SIGINT, on_signal);
	std::signal(SIGTERM, on_signal);
	// 서비스가 끝나 표준 출력이 닫히면 쓰기가 실패하고(Json::emit) 정리한 뒤 끝난다
	std::signal(SIGPIPE, SIG_IGN);
	// libcamera는 기본으로 INFO 줄을 많이 낸다. 서비스의 기록에는 경고부터 남긴다
	setenv("LIBCAMERA_LOG_LEVELS", "*:WARN", 0);
	if (o.threads >= 0)
		cv::setNumThreads(o.threads);
	int rc = 1;
	if (o.cmd == "cameras")
		rc = cmd_cameras();
	else if (o.cmd == "stream")
		rc = cmd_stream(o);
	else if (o.cmd == "selftest")
		rc = cmd_selftest(o);
	else
		usage();
	fflush(stdout);
	// 표준 입력을 읽는 스레드가 아직 막혀 있을 수 있어, 전역 소멸자를 돌리지 않고 끝낸다
	_exit(rc);
}
