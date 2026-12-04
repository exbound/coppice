// What the harness programs share: a node that stays RUNNING, a logger that
// records every transition, and the wait for FileLogger2's writer thread.
#pragma once

#include <behaviortree_cpp/bt_factory.h>
#include <behaviortree_cpp/loggers/abstract_logger.h>
#include <behaviortree_cpp/loggers/bt_file_logger_v2.h>

#include <chrono>
#include <cstddef>
#include <cstdint>
#include <filesystem>
#include <ratio>
#include <stdexcept>
#include <string>
#include <thread>
#include <type_traits>
#include <vector>

// The logger takes T0 from system_clock and transition times from
// high_resolution_clock; the oracle assumes they are one clock, counting
// nanoseconds, as in GCC's libstdc++. Where high_resolution_clock is
// steady_clock (libc++, MSVC), this harness does not compile.
static_assert(std::is_same_v<std::chrono::high_resolution_clock, std::chrono::system_clock>);
static_assert(std::is_same_v<BT::Duration::period, std::nano>);

// An action that stays RUNNING for `ticks` ticks, then succeeds.
class Pending : public BT::StatefulActionNode
{
public:
  Pending(const std::string& name, const BT::NodeConfig& config)
    : BT::StatefulActionNode(name, config)
  {}

  static BT::PortsList providedPorts()
  {
    return { BT::InputPort<int>("ticks") };
  }

  BT::NodeStatus onStart() override
  {
    left_ = getInput<int>("ticks").value();
    return left_ > 0 ? BT::NodeStatus::RUNNING : BT::NodeStatus::SUCCESS;
  }

  BT::NodeStatus onRunning() override
  {
    --left_;
    return left_ > 0 ? BT::NodeStatus::RUNNING : BT::NodeStatus::SUCCESS;
  }

  void onHalted() override
  {}

private:
  int left_ = 0;
};

struct Row
{
  std::int64_t ns;
  std::uint16_t uid;
  int status;
};

// Records every transition with its absolute time, including those to IDLE.
class Recorder : public BT::StatusChangeLogger
{
public:
  explicit Recorder(BT::TreeNode* root) : BT::StatusChangeLogger(root)
  {
    setTimestampType(BT::TimestampType::absolute);
    enableTransitionToIdle(true);
  }

  void callback(BT::Duration timestamp, const BT::TreeNode& node, BT::NodeStatus,
                BT::NodeStatus status) override
  {
    rows.push_back({ static_cast<std::int64_t>(timestamp.count()), node.UID(),
                     static_cast<int>(status) });
  }

  void flush() override
  {}

  std::vector<Row> rows;
};

inline std::string wrap(const std::string& body)
{
  return "<root BTCPP_format=\"4\" main_tree_to_execute=\"Main\">\n" + body + "</root>\n";
}

// FileLogger2's destructor stops its writer thread without draining the
// queue (BT 4.9.0 src/loggers/bt_file_logger_v2.cpp:97-99,135-161), so
// records still queued would be lost. Waits until the writer has flushed
// every record; call it before the logger is destroyed.
inline void wait_for_log(const std::filesystem::path& btlog, std::size_t xml_size,
                         std::size_t records)
{
  const std::uintmax_t full = 31 + xml_size + 9 * records;
  const auto deadline = std::chrono::steady_clock::now() + std::chrono::seconds(10);
  while(std::filesystem::file_size(btlog) != full)
  {
    if(std::chrono::steady_clock::now() > deadline)
    {
      throw std::runtime_error(btlog.string() + ": the logger did not write every record");
    }
    std::this_thread::sleep_for(std::chrono::milliseconds(5));
  }
}
