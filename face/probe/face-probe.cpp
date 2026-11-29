// SPDX-FileCopyrightText: 2026 buntOS contributors
// SPDX-License-Identifier: GPL-3.0-or-later
//
// buntos-face-probe: 얼굴 인식 잠금 해제(ADR-016) 1단계의 시험 도구.
//
// libcamera로 프레임을 받아 OpenCV의 YuNet(FaceDetectorYN)으로 얼굴을 찾고 SFace(FaceRecognizerSF)로 특징을 뽑는다.
// 결과와 시간만 내고 프레임은 어디에도 남기지 않는다. 등록한 얼굴 특징만 root만 읽는 파일에 둔다.
//
// 진짜 영상은 --real을 줄 때만 받는다. 주지 않으면 센서의 시험 무늬(검은 화면)를 켜고, 무늬가 켜지지 않으면
// 카메라를 켜지 않는다. 프레임이 검지 않으면 곧바로 멈춘다(종료 코드 3).
//
// 어두운 프레임을 거르는 방식(밝기에서 가장 어두운 1/8에 든 화소의 비율)은 Howdy(MIT)의 생각을 따랐다.

#include <algorithm>
#include <atomic>
#include <chrono>
#include <climits>
#include <cmath>
#include <condition_variable>
#include <csignal>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <deque>
#include <functional>
#include <map>
#include <memory>
#include <mutex>
#include <string>
#include <vector>

#include <dirent.h>
#include <fcntl.h>
#include <linux/dma-buf.h>
#include <linux/videodev2.h>
#include <strings.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <unistd.h>

#include <libcamera/libcamera.h>

#include <opencv2/core.hpp>
#include <opencv2/core/utility.hpp>
#include <opencv2/imgproc.hpp>
#include <opencv2/objdetect/face.hpp>

namespace {

using Clock = std::chrono::steady_clock;

const char *const kDetectorModel = "face_detection_yunet_2023mar.onnx";
const char *const kRecognizerModel = "face_recognition_sface_2021dec.onnx";
constexpr uint32_t kFeatureDim = 128;
constexpr uint32_t kFeatureMagic = 0x31504642; // "BFP1"
constexpr uint32_t kMaxFeatures = 64;
// 시험 무늬일 때 받아들이는 가장 밝은 평균 밝기(0~255). 무늬는 소프트 ISP를 거쳐 0이 된다
constexpr double kPatternMaxLuma = 16.0;

std::atomic<bool> g_stop{false};
Clock::time_point g_t0;

double ms_since(Clock::time_point t)
{
	return std::chrono::duration<double, std::milli>(Clock::now() - t).count();
}

void on_signal(int)
{
	g_stop = true;
}

// 시간 값을 모아 중앙값과 백분위를 낸다
class Series
{
public:
	void add(double ms) { values_.push_back(ms); }
	size_t size() const { return values_.size(); }
	std::string summary() const
	{
		if (values_.empty())
			return "-";
		std::vector<double> s = values_;
		std::sort(s.begin(), s.end());
		auto at = [&](double q) { return s[static_cast<size_t>(std::lround(q * static_cast<double>(s.size() - 1)))]; };
		char b[160];
		snprintf(b, sizeof(b), "n %zu, median %.1f, p90 %.1f, min %.1f, max %.1f ms", s.size(), at(0.5), at(0.9),
			 s.front(), s.back());
		return b;
	}

private:
	std::vector<double> values_;
};

struct Options {
	std::string cmd;
	std::string models;
	std::string features;
	std::string camera;
	bool real = false;
	bool force = false;
	bool clahe = false;
	bool timeout_given = false;
	int frames = 60;
	int runs = 20;
	int rotate = 0;
	int width = 1632;
	int height = 1224;
	int detect_width = 640;
	int samples = 5;
	// OpenCV의 스레드 수(-1은 OpenCV의 기본값). TB375FC에서 8개보다 2개일 때 얼굴 찾기가 빠르고 CPU를 덜 썼다
	int threads = 2;
	int min_face = 80;
	double score = 0.9;
	double nms = 0.3;
	// OpenCV 예제(samples/dnn/face_detect.cpp)의 같은 사람 기준. 이 카메라로 다시 정한다
	double threshold = 0.363;
	double dark = 60.0;
	double timeout = 4.0;
};

void usage()
{
	fprintf(stderr,
		"usage: buntos-face-probe selftest|bench|enroll|verify --models DIR [options]\n"
		"  selftest                        models and OpenCV only, no camera\n"
		"  bench                           stream frames and time each step\n"
		"  enroll --features FILE --real   store face features of the person in front\n"
		"  verify --features FILE --real   one unlock attempt against the stored features\n"
		"options: --real --frames N --runs N --rotate 0|90|180|270 --size WxH --detect-width N\n"
		"         --samples N --threads N --min-face PX --score S --threshold T --dark PERCENT\n"
		"         --timeout S --camera ID --clahe --force\n"
		"without --real the sensor test pattern (a black frame) is turned on and checked\n");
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
		if (a == "--models")
			o.models = value();
		else if (a == "--features")
			o.features = value();
		else if (a == "--camera")
			o.camera = value();
		else if (a == "--real")
			o.real = true;
		else if (a == "--force")
			o.force = true;
		else if (a == "--clahe")
			o.clahe = true;
		else if (a == "--frames")
			o.frames = atoi(value());
		else if (a == "--runs")
			o.runs = atoi(value());
		else if (a == "--rotate")
			o.rotate = atoi(value());
		else if (a == "--detect-width")
			o.detect_width = atoi(value());
		else if (a == "--samples")
			o.samples = atoi(value());
		else if (a == "--threads")
			o.threads = atoi(value());
		else if (a == "--min-face")
			o.min_face = atoi(value());
		else if (a == "--score")
			o.score = atof(value());
		else if (a == "--threshold")
			o.threshold = atof(value());
		else if (a == "--dark")
			o.dark = atof(value());
		else if (a == "--timeout") {
			o.timeout = atof(value());
			o.timeout_given = true;
		} else if (a == "--size") {
			if (sscanf(value(), "%dx%d", &o.width, &o.height) != 2)
				return false;
		} else {
			fprintf(stderr, "unknown option %s\n", a.c_str());
			return false;
		}
	}
	if (o.models.empty()) {
		fprintf(stderr, "--models is required\n");
		return false;
	}
	if (o.rotate % 90 || o.rotate < 0 || o.rotate > 270 || o.frames < 1 || o.runs < 1 || o.samples < 1 ||
	    o.detect_width < 64 || o.width < 64 || o.height < 64) {
		fprintf(stderr, "bad option value\n");
		return false;
	}
	return true;
}

void print_resources()
{
	rusage ru = {};
	getrusage(RUSAGE_SELF, &ru);
	printf("cpu: user %.2f s, system %.2f s, peak memory %ld MiB\n",
	       static_cast<double>(ru.ru_utime.tv_sec) + static_cast<double>(ru.ru_utime.tv_usec) / 1e6,
	       static_cast<double>(ru.ru_stime.tv_sec) + static_cast<double>(ru.ru_stime.tv_usec) / 1e6,
	       ru.ru_maxrss / 1024);
}

// 얼굴 찾기(YuNet)와 특징 뽑기(SFace)
struct Engine {
	cv::Ptr<cv::FaceDetectorYN> detector;
	cv::Ptr<cv::FaceRecognizerSF> recognizer;
	cv::Size input;

	bool load(const Options &o, double &ms)
	{
		const auto t = Clock::now();
		try {
			detector = cv::FaceDetectorYN::create(o.models + "/" + kDetectorModel, "", cv::Size(320, 320),
							      static_cast<float>(o.score), static_cast<float>(o.nms), 5000);
			recognizer = cv::FaceRecognizerSF::create(o.models + "/" + kRecognizerModel, "");
		} catch (const cv::Exception &e) {
			fprintf(stderr, "model load failed: %s\n", e.what());
			return false;
		}
		ms = ms_since(t);
		return detector && recognizer;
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

	double similarity(const cv::Mat &a, const cv::Mat &b) const
	{
		return recognizer->match(a, b, cv::FaceRecognizerSF::FR_COSINE);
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

// libcamera는 요청이 끝나면 자기 스레드에서 알린다. 끝난 요청을 모아 두고 주 스레드가 꺼낸다
std::mutex g_mutex;
std::condition_variable g_cond;
std::deque<libcamera::Request *> g_completed;

void on_request_completed(libcamera::Request *request)
{
	{
		std::lock_guard<std::mutex> lock(g_mutex);
		g_completed.push_back(request);
	}
	g_cond.notify_one();
}

// 받는 형식의 채널 수. 0이면 다루지 않는 형식이다
int channels_of(const libcamera::PixelFormat &f)
{
	namespace fmt = libcamera::formats;
	if (f == fmt::RGB888 || f == fmt::BGR888)
		return 3;
	if (f == fmt::XRGB8888 || f == fmt::ARGB8888 || f == fmt::XBGR8888 || f == fmt::ABGR8888)
		return 4;
	return 0;
}

// libcamera 카메라 하나의 스트림 하나
class Source
{
public:
	~Source() { close(); }

	bool open(const Options &o)
	{
		auto t = Clock::now();
		manager_ = std::make_unique<libcamera::CameraManager>();
		if (manager_->start()) {
			fprintf(stderr, "camera manager did not start\n");
			return false;
		}
		ms_manager = ms_since(t);
		if (manager_->cameras().empty()) {
			fprintf(stderr, "no camera\n");
			return false;
		}
		camera_ = o.camera.empty() ? manager_->cameras().front() : manager_->get(o.camera);
		if (!camera_) {
			fprintf(stderr, "camera %s not found\n", o.camera.c_str());
			return false;
		}
		id = camera_->id();
		if (auto m = camera_->properties().get(libcamera::properties::Model))
			model = *m;

		t = Clock::now();
		if (camera_->acquire()) {
			fprintf(stderr, "camera is in use\n");
			return false;
		}
		acquired_ = true;
		ms_acquire = ms_since(t);

		t = Clock::now();
		config_ = camera_->generateConfiguration({ libcamera::StreamRole::Viewfinder });
		if (!config_ || config_->empty()) {
			fprintf(stderr, "no stream configuration\n");
			return false;
		}
		libcamera::StreamConfiguration &sc = config_->at(0);
		sc.size = libcamera::Size(static_cast<unsigned int>(o.width), static_cast<unsigned int>(o.height));
		// 메모리 순서가 B, G, R이다(DRM 형식 이름은 작은 끝 기준). OpenCV가 그대로 읽는다
		sc.pixelFormat = libcamera::formats::RGB888;
		sc.bufferCount = 4;
		if (config_->validate() == libcamera::CameraConfiguration::Invalid) {
			fprintf(stderr, "stream configuration is invalid\n");
			return false;
		}
		if (!channels_of(sc.pixelFormat)) {
			fprintf(stderr, "unsupported output format %s\n", sc.pixelFormat.toString().c_str());
			return false;
		}
		if (camera_->configure(config_.get())) {
			fprintf(stderr, "configure failed\n");
			return false;
		}
		ms_configure = ms_since(t);
		format = sc.pixelFormat;
		width = sc.size.width;
		height = sc.size.height;
		stride = sc.stride;
		stream_ = sc.stream();

		t = Clock::now();
		allocator_ = std::make_unique<libcamera::FrameBufferAllocator>(camera_);
		if (allocator_->allocate(stream_) < 0) {
			fprintf(stderr, "buffer allocation failed\n");
			return false;
		}
		for (const std::unique_ptr<libcamera::FrameBuffer> &b : allocator_->buffers(stream_)) {
			// 묶음 RGB는 평면이 하나다
			const libcamera::FrameBuffer::Plane &p = b->planes()[0];
			const size_t length = static_cast<size_t>(p.offset) + p.length;
			void *addr = mmap(nullptr, length, PROT_READ, MAP_SHARED, p.fd.get(), 0);
			if (addr == MAP_FAILED) {
				perror("mmap");
				return false;
			}
			maps_[b.get()] = { addr, length, static_cast<const uint8_t *>(addr) + p.offset, p.fd.get() };
			std::unique_ptr<libcamera::Request> r = camera_->createRequest();
			if (!r || r->addBuffer(stream_, b.get())) {
				fprintf(stderr, "request setup failed\n");
				return false;
			}
			requests_.push_back(std::move(r));
		}
		ms_alloc = ms_since(t);
		camera_->requestCompleted.connect(on_request_completed);
		connected_ = true;
		return true;
	}

	bool start()
	{
		const auto t = Clock::now();
		if (camera_->start()) {
			fprintf(stderr, "camera start failed\n");
			return false;
		}
		started_ = true;
		ms_start = ms_since(t);
		for (const std::unique_ptr<libcamera::Request> &r : requests_) {
			if (camera_->queueRequest(r.get())) {
				fprintf(stderr, "queueing a request failed\n");
				return false;
			}
		}
		return true;
	}

	// 끝난 요청 하나를 기다린다. 시간이 다 되거나 멈추라는 신호가 오면 nullptr
	libcamera::Request *wait(int timeout_ms)
	{
		const auto deadline = Clock::now() + std::chrono::milliseconds(timeout_ms);
		std::unique_lock<std::mutex> lock(g_mutex);
		while (g_completed.empty()) {
			if (g_stop || Clock::now() >= deadline)
				return nullptr;
			g_cond.wait_for(lock, std::chrono::milliseconds(100));
		}
		libcamera::Request *r = g_completed.front();
		g_completed.pop_front();
		return r;
	}

	bool requeue(libcamera::Request *r)
	{
		r->reuse(libcamera::Request::ReuseBuffers);
		return camera_->queueRequest(r) == 0;
	}

	// GPU가 쓴 버퍼를 CPU로 읽기 전후에 캐시를 맞춘다
	const uint8_t *begin_read(const libcamera::FrameBuffer *b)
	{
		const Mapping &m = maps_.at(b);
		dma_buf_sync sync = {};
		sync.flags = DMA_BUF_SYNC_START | DMA_BUF_SYNC_READ;
		ioctl(m.fd, DMA_BUF_IOCTL_SYNC, &sync);
		return m.data;
	}

	void end_read(const libcamera::FrameBuffer *b)
	{
		const Mapping &m = maps_.at(b);
		dma_buf_sync sync = {};
		sync.flags = DMA_BUF_SYNC_END | DMA_BUF_SYNC_READ;
		ioctl(m.fd, DMA_BUF_IOCTL_SYNC, &sync);
	}

	void close()
	{
		if (started_) {
			camera_->stop();
			started_ = false;
		}
		if (connected_) {
			camera_->requestCompleted.disconnect(on_request_completed);
			connected_ = false;
		}
		{
			std::lock_guard<std::mutex> lock(g_mutex);
			g_completed.clear();
		}
		requests_.clear();
		for (auto &entry : maps_)
			munmap(entry.second.addr, entry.second.length);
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
		if (manager_) {
			manager_->stop();
			manager_.reset();
		}
	}

	std::string id;
	std::string model;
	libcamera::PixelFormat format;
	unsigned int width = 0;
	unsigned int height = 0;
	unsigned int stride = 0;
	double ms_manager = 0;
	double ms_acquire = 0;
	double ms_configure = 0;
	double ms_alloc = 0;
	double ms_start = 0;

private:
	struct Mapping {
		void *addr;
		size_t length;
		const uint8_t *data;
		int fd;
	};
	std::unique_ptr<libcamera::CameraManager> manager_;
	std::shared_ptr<libcamera::Camera> camera_;
	std::unique_ptr<libcamera::CameraConfiguration> config_;
	std::unique_ptr<libcamera::FrameBufferAllocator> allocator_;
	std::vector<std::unique_ptr<libcamera::Request>> requests_;
	std::map<const libcamera::FrameBuffer *, Mapping> maps_;
	libcamera::Stream *stream_ = nullptr;
	bool acquired_ = false;
	bool connected_ = false;
	bool started_ = false;
};

// 센서의 시험 무늬. libcamera가 모르는 센서에서는 이 컨트롤을 건드리지 않아, 센서 부속 장치 노드에서 직접 켠다
class TestPattern
{
public:
	~TestPattern() { off(); }

	bool on(const std::string &model)
	{
		if (model.empty())
			return false;
		DIR *d = opendir("/sys/class/video4linux");
		if (!d)
			return false;
		std::string node;
		while (dirent *e = readdir(d)) {
			if (strncmp(e->d_name, "v4l-subdev", 10))
				continue;
			char path[300];
			char name[128] = "";
			snprintf(path, sizeof(path), "/sys/class/video4linux/%s/name", e->d_name);
			FILE *f = fopen(path, "r");
			if (!f)
				continue;
			if (fgets(name, sizeof(name), f) && !strncasecmp(name, model.c_str(), model.size()))
				node = std::string("/dev/") + e->d_name;
			fclose(f);
		}
		closedir(d);
		if (node.empty())
			return false;
		fd_ = ::open(node.c_str(), O_RDWR | O_CLOEXEC);
		if (fd_ < 0)
			return false;
		v4l2_control c = {};
		c.id = V4L2_CID_TEST_PATTERN;
		c.value = 1;
		if (ioctl(fd_, VIDIOC_S_CTRL, &c))
			return false;
		set_ = true;
		node_ = node;
		return is_on();
	}

	bool is_on() const
	{
		v4l2_control c = {};
		c.id = V4L2_CID_TEST_PATTERN;
		return fd_ >= 0 && !ioctl(fd_, VIDIOC_G_CTRL, &c) && c.value == 1;
	}

	void off()
	{
		if (set_) {
			v4l2_control c = {};
			c.id = V4L2_CID_TEST_PATTERN;
			c.value = 0;
			ioctl(fd_, VIDIOC_S_CTRL, &c);
			set_ = false;
		}
		if (fd_ >= 0) {
			::close(fd_);
			fd_ = -1;
		}
	}

	const std::string &node() const { return node_; }

private:
	int fd_ = -1;
	bool set_ = false;
	std::string node_;
};

// 얼굴 찾기에 넣는 프레임: 줄이고 돌린 BGR 복사본과 밝기
struct Frame {
	cv::Mat bgr;
	double luma = 0; // 평균 밝기(0~255)
	double dark = 0; // 가장 어두운 1/8(0~31)에 든 화소의 비율(%)
};

void prepare(const uint8_t *data, const Source &s, const Options &o, Frame &f)
{
	const int ch = channels_of(s.format);
	const cv::Mat view(static_cast<int>(s.height), static_cast<int>(s.width), ch == 3 ? CV_8UC3 : CV_8UC4,
			   const_cast<uint8_t *>(data), s.stride);
	const int dw = o.detect_width;
	const int dh = static_cast<int>(std::lround(static_cast<double>(s.height) * dw / s.width));
	cv::Mat small;
	cv::resize(view, small, cv::Size(dw, dh), 0, 0, cv::INTER_AREA);

	namespace fmt = libcamera::formats;
	if (s.format == fmt::RGB888)
		f.bgr = small;
	else if (s.format == fmt::BGR888)
		cv::cvtColor(small, f.bgr, cv::COLOR_RGB2BGR);
	else if (s.format == fmt::XRGB8888 || s.format == fmt::ARGB8888)
		cv::cvtColor(small, f.bgr, cv::COLOR_BGRA2BGR);
	else
		cv::cvtColor(small, f.bgr, cv::COLOR_RGBA2BGR);

	if (o.rotate) {
		cv::Mat r;
		cv::rotate(f.bgr, r,
			   o.rotate == 90    ? cv::ROTATE_90_CLOCKWISE
			   : o.rotate == 180 ? cv::ROTATE_180
					     : cv::ROTATE_90_COUNTERCLOCKWISE);
		f.bgr = r;
	}

	cv::Mat gray;
	cv::cvtColor(f.bgr, gray, cv::COLOR_BGR2GRAY);
	f.luma = cv::mean(gray)[0];
	f.dark = 100.0 * cv::countNonZero(gray < 32) / static_cast<double>(gray.total());

	if (o.clahe) {
		cv::Mat ycc;
		std::vector<cv::Mat> planes;
		cv::cvtColor(f.bgr, ycc, cv::COLOR_BGR2YCrCb);
		cv::split(ycc, planes);
		cv::createCLAHE(2.0, cv::Size(8, 8))->apply(planes[0], planes[0]);
		cv::merge(planes, ycc);
		cv::cvtColor(ycc, f.bgr, cv::COLOR_YCrCb2BGR);
	}
}

struct StreamStats {
	unsigned int frames = 0;
	unsigned int gaps = 0;
	unsigned int errors = 0;
	double first_ms = -1; // start를 부른 때부터 첫 프레임까지
	uint64_t first_ts = 0;
	uint64_t last_ts = 0;
	double max_luma = 0;
	Series prepare_ms;
};

// 카메라를 켜고 프레임마다 fn을 부른다. fn이 false를 내거나 시간·장수가 다 되면 멈춘다.
// 시험 무늬일 때는 무늬가 켜져 있고 프레임이 검은지 지킨다. 어기면 3을 낸다
int stream(const Options &o, Source &s, TestPattern &tp, double limit_s, unsigned int max_frames, StreamStats &st,
	   const std::function<bool(Frame &)> &fn)
{
	int rc = 0;
	const auto t_start = Clock::now();
	if (!s.start()) {
		s.close();
		tp.off();
		return 1;
	}
	unsigned int prev_seq = 0;
	while (!g_stop && st.frames < max_frames) {
		if (limit_s > 0 && ms_since(t_start) > limit_s * 1000)
			break;
		libcamera::Request *r = s.wait(2000);
		if (!r) {
			if (!g_stop)
				printf("no frame for 2 s after %u frames\n", st.frames);
			break;
		}
		if (r->status() == libcamera::Request::RequestCancelled)
			continue;
		const libcamera::FrameBuffer *b = r->buffers().begin()->second;
		const libcamera::FrameMetadata &md = b->metadata();
		if (md.status != libcamera::FrameMetadata::FrameSuccess) {
			st.errors++;
			s.requeue(r);
			continue;
		}
		if (!st.frames) {
			st.first_ms = ms_since(t_start);
			st.first_ts = md.timestamp;
			if (!o.real && !tp.is_on()) {
				printf("safety stop: the sensor test pattern is off\n");
				rc = 3;
				break;
			}
		} else if (md.sequence != prev_seq + 1) {
			st.gaps++;
		}
		prev_seq = md.sequence;
		st.last_ts = md.timestamp;

		Frame f;
		const auto t = Clock::now();
		const uint8_t *data = s.begin_read(b);
		prepare(data, s, o, f);
		s.end_read(b);
		st.prepare_ms.add(ms_since(t));
		s.requeue(r);
		st.frames++;
		st.max_luma = std::max(st.max_luma, f.luma);
		if (!o.real && f.luma > kPatternMaxLuma) {
			printf("safety stop: frame %u is not black (mean luma %.1f); the test pattern did not hold\n",
			       st.frames, f.luma);
			f.bgr.release();
			rc = 3;
			break;
		}
		if (!fn(f))
			break;
	}
	s.close();
	tp.off();
	return rc;
}

void print_camera(const Source &s, const TestPattern &tp, double open_ms)
{
	printf("camera: %s (model %s)\n", s.id.c_str(), s.model.empty() ? "?" : s.model.c_str());
	printf("stream: %ux%u %s, stride %u\n", s.width, s.height, s.format.toString().c_str(), s.stride);
	printf("open: %.1f ms (manager %.1f, acquire %.1f, configure %.1f, buffers %.1f)\n", open_ms, s.ms_manager,
	       s.ms_acquire, s.ms_configure, s.ms_alloc);
	if (!tp.node().empty())
		printf("test pattern: on (%s)\n", tp.node().c_str());
}

void print_stream(const Source &s, const StreamStats &st)
{
	const double span = st.last_ts > st.first_ts ? static_cast<double>(st.last_ts - st.first_ts) / 1e9 : 0;
	printf("frames: %u, sequence gaps %u, errors %u, %.2f frames/s\n", st.frames, st.gaps, st.errors,
	       span > 0 ? (st.frames - 1) / span : 0.0);
	printf("start: start call %.1f ms, first frame %.0f ms after the start call\n", s.ms_start, st.first_ms);
	printf("prepare (resize, convert, brightness): %s\n", st.prepare_ms.summary().c_str());
	printf("brightest frame: mean luma %.1f\n", st.max_luma);
}

bool write_features(const std::string &path, const std::vector<cv::Mat> &features)
{
	const std::string tmp = path + ".tmp";
	const int fd = ::open(tmp.c_str(), O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0600);
	if (fd < 0) {
		perror(tmp.c_str());
		return false;
	}
	const uint32_t head[3] = { kFeatureMagic, kFeatureDim, static_cast<uint32_t>(features.size()) };
	bool ok = write(fd, head, sizeof(head)) == static_cast<ssize_t>(sizeof(head));
	for (const cv::Mat &f : features) {
		const cv::Mat row = f.reshape(1, 1);
		if (!ok || row.type() != CV_32F || row.total() != kFeatureDim) {
			ok = false;
			break;
		}
		ok = write(fd, row.ptr<float>(), kFeatureDim * sizeof(float)) ==
		     static_cast<ssize_t>(kFeatureDim * sizeof(float));
	}
	ok = ok && fsync(fd) == 0;
	::close(fd);
	if (!ok || rename(tmp.c_str(), path.c_str())) {
		unlink(tmp.c_str());
		fprintf(stderr, "could not write %s\n", path.c_str());
		return false;
	}
	return true;
}

bool read_features(const std::string &path, std::vector<cv::Mat> &features)
{
	const int fd = ::open(path.c_str(), O_RDONLY | O_CLOEXEC);
	if (fd < 0) {
		perror(path.c_str());
		return false;
	}
	struct stat sb = {};
	if (!fstat(fd, &sb) && (sb.st_mode & 077))
		printf("warning: %s is readable by others (mode %03o)\n", path.c_str(), sb.st_mode & 0777);
	uint32_t head[3] = {};
	bool ok = read(fd, head, sizeof(head)) == static_cast<ssize_t>(sizeof(head)) && head[0] == kFeatureMagic &&
		  head[1] == kFeatureDim && head[2] >= 1 && head[2] <= kMaxFeatures;
	for (uint32_t i = 0; ok && i < head[2]; i++) {
		cv::Mat f(1, kFeatureDim, CV_32F);
		ok = read(fd, f.ptr<float>(), kFeatureDim * sizeof(float)) ==
		     static_cast<ssize_t>(kFeatureDim * sizeof(float));
		features.push_back(f);
	}
	::close(fd);
	if (!ok)
		fprintf(stderr, "%s is not a features file\n", path.c_str());
	return ok;
}

int cmd_selftest(const Options &o)
{
	Engine e;
	double load_ms = 0;
	if (!e.load(o, load_ms))
		return 1;
	printf("models: loaded in %.1f ms\n", load_ms);

	const cv::Mat black(480, 640, CV_8UC3, cv::Scalar::all(0));
	Series det;
	int found = 0;
	for (int i = 0; i < o.runs; i++) {
		const auto t = Clock::now();
		found += e.detect(black).rows;
		det.add(ms_since(t));
	}
	printf("detect 640x480 (black): %s, faces %d\n", det.summary().c_str(), found);

	// 지어낸 얼굴 상자로 맞춰 자르기와 특징 뽑기를 돌린다(무작위 화소, 씨앗 고정)
	cv::Mat noise(480, 640, CV_8UC3);
	cv::RNG rng(20261130);
	rng.fill(noise, cv::RNG::UNIFORM, 0, 256);
	const cv::Mat box = (cv::Mat_<float>(1, 15) << 200, 120, 240, 240, 270, 200, 370, 200, 320, 250, 280, 300,
			     360, 300, 0.99f);
	cv::Mat aligned;
	e.recognizer->alignCrop(noise, box, aligned);
	Series rec;
	cv::Mat feature;
	for (int i = 0; i < o.runs; i++) {
		const auto t = Clock::now();
		feature = e.feature(noise, box);
		rec.add(ms_since(t));
	}
	const double self = e.similarity(feature, feature);
	printf("align %dx%d, feature: %s, %zu values (%s), self cosine %.3f\n", aligned.cols, aligned.rows,
	       rec.summary().c_str(), feature.total(), feature.type() == CV_32F ? "float32" : "other type", self);
	print_resources();
	const bool ok = !found && aligned.cols == 112 && aligned.rows == 112 && feature.total() == kFeatureDim &&
			self > 0.999;
	printf("selftest: %s\n", ok ? "ok" : "FAILED");
	return ok ? 0 : 1;
}

int cmd_bench(const Options &o)
{
	printf("real image: %s\n", o.real ? "yes (the camera sees what is in front of it)" : "no (sensor test pattern)");
	Engine e;
	double load_ms = 0;
	if (!e.load(o, load_ms))
		return 1;
	printf("models: loaded in %.1f ms\n", load_ms);

	Source s;
	const auto t_open = Clock::now();
	if (!s.open(o))
		return 1;
	const double open_ms = ms_since(t_open);
	TestPattern tp;
	if (!o.real && !tp.on(s.model)) {
		fprintf(stderr, "could not turn on the sensor test pattern (model %s); not streaming without --real\n",
			s.model.c_str());
		return 1;
	}
	print_camera(s, tp, open_ms);

	Series det_ms, feat_ms;
	unsigned int with_face = 0, dark = 0;
	StreamStats st;
	const int rc = stream(o, s, tp, 0, static_cast<unsigned int>(o.frames), st, [&](Frame &f) {
		if (o.dark > 0 && f.dark > o.dark)
			dark++;
		auto t = Clock::now();
		const cv::Mat faces = e.detect(f.bgr);
		det_ms.add(ms_since(t));
		const int i = largest_face(faces);
		if (i >= 0) {
			with_face++;
			t = Clock::now();
			e.feature(f.bgr, faces.row(i));
			feat_ms.add(ms_since(t));
		}
		return true;
	});
	print_stream(s, st);
	printf("detect %dx%d: %s\n", e.input.width, e.input.height, det_ms.summary().c_str());
	if (feat_ms.size())
		printf("feature: %s\n", feat_ms.summary().c_str());
	printf("frames with a face: %u, dark frames: %u\n", with_face, dark);
	print_resources();
	return rc;
}

int cmd_enroll(const Options &o)
{
	if (!o.real || o.features.empty()) {
		fprintf(stderr, "enroll needs --real and --features FILE\n");
		return 1;
	}
	struct stat sb = {};
	if (!o.force && !stat(o.features.c_str(), &sb)) {
		fprintf(stderr, "%s exists; --force replaces it\n", o.features.c_str());
		return 1;
	}
	printf("real image: yes (the camera sees what is in front of it)\n");
	Engine e;
	double load_ms = 0;
	if (!e.load(o, load_ms))
		return 1;
	Source s;
	const auto t_open = Clock::now();
	if (!s.open(o))
		return 1;
	TestPattern tp;
	print_camera(s, tp, ms_since(t_open));

	std::vector<cv::Mat> features;
	unsigned int none = 0, many = 0, small = 0, dark = 0, accepted = 0;
	StreamStats st;
	const double limit = o.timeout_given ? o.timeout : 20.0;
	const int rc = stream(o, s, tp, limit, UINT_MAX, st, [&](Frame &f) {
		if (o.dark > 0 && f.dark > o.dark) {
			dark++;
			return true;
		}
		const cv::Mat faces = e.detect(f.bgr);
		if (faces.rows == 0) {
			none++;
			return true;
		}
		if (faces.rows > 1) {
			many++;
			return true;
		}
		if (faces.at<float>(0, 2) < static_cast<float>(o.min_face)) {
			small++;
			return true;
		}
		// 거의 같은 프레임만 모이지 않게 세 장에 한 장을 쓴다
		if (accepted++ % 3)
			return true;
		features.push_back(e.feature(f.bgr, faces.row(0)));
		printf("sample %zu: face %.0f px, score %.3f\n", features.size(), faces.at<float>(0, 2),
		       faces.at<float>(0, 14));
		return features.size() < static_cast<size_t>(o.samples);
	});
	print_stream(s, st);
	printf("skipped: no face %u, more than one face %u, face too small %u, dark %u\n", none, many, small, dark);
	if (rc)
		return rc;
	if (features.size() < static_cast<size_t>(o.samples)) {
		printf("enroll: not enough samples (%zu of %d)\n", features.size(), o.samples);
		return 2;
	}
	double lowest = 1, sum = 0;
	int pairs = 0;
	for (size_t i = 0; i < features.size(); i++) {
		for (size_t j = i + 1; j < features.size(); j++) {
			const double c = e.similarity(features[i], features[j]);
			lowest = std::min(lowest, c);
			sum += c;
			pairs++;
		}
	}
	if (pairs)
		printf("samples agree: lowest cosine %.3f, mean %.3f\n", lowest, sum / pairs);
	if (!write_features(o.features, features))
		return 1;
	printf("enroll: stored %zu features in %s (mode 0600)\n", features.size(), o.features.c_str());
	print_resources();
	return 0;
}

int cmd_verify(const Options &o)
{
	if (!o.real || o.features.empty()) {
		fprintf(stderr, "verify needs --real and --features FILE\n");
		return 1;
	}
	std::vector<cv::Mat> enrolled;
	if (!read_features(o.features, enrolled))
		return 1;
	printf("real image: yes (the camera sees what is in front of it)\n");
	Engine e;
	double load_ms = 0;
	if (!e.load(o, load_ms))
		return 1;
	printf("models: loaded in %.1f ms\n", load_ms);
	Source s;
	const auto t_open = Clock::now();
	if (!s.open(o))
		return 1;
	TestPattern tp;
	print_camera(s, tp, ms_since(t_open));

	double best = -1;
	bool match = false;
	unsigned int with_face = 0, dark = 0;
	Clock::time_point t_decision;
	Series feat_ms;
	StreamStats st;
	const int rc = stream(o, s, tp, o.timeout, UINT_MAX, st, [&](Frame &f) {
		if (o.dark > 0 && f.dark > o.dark) {
			dark++;
			return true;
		}
		const cv::Mat faces = e.detect(f.bgr);
		const int i = largest_face(faces);
		if (i < 0 || faces.at<float>(i, 2) < static_cast<float>(o.min_face))
			return true;
		with_face++;
		const auto t = Clock::now();
		const cv::Mat feature = e.feature(f.bgr, faces.row(i));
		feat_ms.add(ms_since(t));
		for (const cv::Mat &x : enrolled)
			best = std::max(best, e.similarity(feature, x));
		if (best >= o.threshold) {
			match = true;
			t_decision = Clock::now();
			return false;
		}
		return true;
	});
	printf("result: %s, best cosine %.3f (threshold %.3f)\n", match ? "match" : "no match", best, o.threshold);
	printf("frames with a face: %u, dark frames: %u, feature: %s\n", with_face, dark, feat_ms.summary().c_str());
	if (match) {
		const auto since = [&](Clock::time_point t) {
			return std::chrono::duration<double, std::milli>(t_decision - t).count();
		};
		printf("decision: %.0f ms after the program started, %.0f ms after the camera open began\n", since(g_t0),
		       since(t_open));
	}
	print_stream(s, st);
	print_resources();
	return rc ? rc : (match ? 0 : 2);
}

} // namespace

int main(int argc, char **argv)
{
	g_t0 = Clock::now();
	setvbuf(stdout, nullptr, _IOLBF, 0);
	Options o;
	if (!parse(argc, argv, o)) {
		usage();
		return 1;
	}
	std::signal(SIGINT, on_signal);
	std::signal(SIGTERM, on_signal);
	if (o.threads >= 0)
		cv::setNumThreads(o.threads);
	printf("buntos-face-probe 0.1.0, OpenCV %s, %d threads\n", cv::getVersionString().c_str(), cv::getNumThreads());
	if (o.cmd == "selftest")
		return cmd_selftest(o);
	if (o.cmd == "bench")
		return cmd_bench(o);
	if (o.cmd == "enroll")
		return cmd_enroll(o);
	if (o.cmd == "verify")
		return cmd_verify(o);
	usage();
	return 1;
}
