// Serves a BehaviorTree.CPP 4.9.0 Groot2Publisher for the live-monitor oracle
// of spec §8 (F13-F16). The tree moves only on command, so it is quiescent
// while a client samples it.
//
// Prints "port <n>" once it listens, then answers each line on standard input
// with one reply on standard output, and exits at end of input:
//
//   tick [n]            ticks n times (default 1)                 ok
//   halt                halts the tree                            ok
//   nodes               "<uid>:<name>" of every node, in the publisher's order
//   xml                 "<bytes>", a line break, then WriteTreeToXML's output
//   blackboard <tree>   the library's JSON dump of one subtree's blackboard
//   transitions         "<uid>:<status>" of every transition so far
//   log <file>          starts a FileLogger2 on the tree          ok
//   endlog              ends it, every record written             ok
//   restart             replaces the publisher, on the same port  ok
//
// Usage: monitor_harness

#include "common.h"

#include <behaviortree_cpp/json_export.h>
#include <behaviortree_cpp/loggers/groot2_publisher.h>
#include <behaviortree_cpp/xml_parsing.h>

#include <unistd.h>

#include <iostream>
#include <memory>
#include <sstream>
#include <stdexcept>
#include <string>

struct Point
{
  double x = 0;
  double y = 0;
};

BT_JSON_CONVERTER(Point, point)
{
  add_field("x", &point.x);
  add_field("y", &point.y);
}

namespace
{

// The subtree is named as its ID, which gives its node and its tree different
// _fullpath values. One tick leaves "waits" RUNNING, "skips" SKIPPED, "fails"
// IDLE after FAILURE, and the subtree's "works" IDLE after SUCCESS.
const char* const TREE = R"(<BehaviorTree ID="Main">
<Sequence name="steps">
<Script name="sets" code="count:=3; ratio:=1.5; label:='a;b'"/>
<SubTree ID="Inner" name="Inner"/>
<Skips name="skips"/>
<Pending name="waits" ticks="3"/>
</Sequence>
</BehaviorTree>
<BehaviorTree ID="Inner">
<Fallback name="either">
<AlwaysFailure name="fails"/>
<Script name="works" code="deep:=7"/>
</Fallback>
</BehaviorTree>
)";

std::unique_ptr<BT::Groot2Publisher> publish(const BT::Tree& tree, unsigned& port)
{
  // The publisher binds its port and the next one, and cannot be asked for a
  // free pair: try pairs below Linux's ephemeral range.
  const bool fixed = port != 0;
  const unsigned first = static_cast<unsigned>(getpid()) % 5000;
  for(unsigned i = 0;; ++i)
  {
    const unsigned candidate = fixed ? port : 20000 + 2 * ((first + i) % 5000);
    try
    {
      auto publisher = std::make_unique<BT::Groot2Publisher>(tree, candidate);
      port = candidate;
      return publisher;
    }
    catch(const std::exception&)
    {
      if(i == 100)
      {
        throw;
      }
      std::this_thread::sleep_for(std::chrono::milliseconds(10));
    }
  }
}

void serve()
{
  BT::RegisterJsonDefinition<Point>();
  BT::BehaviorTreeFactory factory;
  factory.registerNodeType<Pending>("Pending");
  // A simple action sets the status it returns, SKIPPED included (BT 4.9.0
  // src/action_node.cpp:35-51), unlike a node its precondition skips.
  factory.registerSimpleAction("Skips",
                               [](BT::TreeNode&) { return BT::NodeStatus::SKIPPED; });
  BT::Tree tree = factory.createTreeFromText(wrap(TREE));
  tree.rootBlackboard()->set("point", Point{ 0.5, -2.0 });

  const std::string xml = BT::WriteTreeToXML(tree, true, true);
  Recorder recorder(tree.rootNode());
  std::unique_ptr<BT::FileLogger2> log;
  std::string log_path;
  std::size_t log_start = 0;

  unsigned port = 0;
  auto publisher = publish(tree, port);
  std::cout << "port " << port << std::endl;

  std::string line;
  while(std::getline(std::cin, line))
  {
    std::istringstream words(line);
    std::string command;
    words >> command;
    std::ostringstream reply;
    if(command == "tick")
    {
      int n = 1;
      words >> n;
      for(int i = 0; i < (words ? n : 1); ++i)
      {
        tree.tickOnce();
      }
      reply << "ok";
    }
    else if(command == "halt")
    {
      tree.haltTree();
      reply << "ok";
    }
    else if(command == "nodes")
    {
      for(const auto& subtree : tree.subtrees)
      {
        for(const auto& node : subtree->nodes)
        {
          reply << node->UID() << ':' << node->name() << ' ';
        }
      }
    }
    else if(command == "xml")
    {
      reply << xml.size() << '\n' << xml;
    }
    else if(command == "blackboard")
    {
      std::string name;
      words >> name;
      for(const auto& subtree : tree.subtrees)
      {
        if((subtree->instance_name.empty() ? subtree->tree_ID : subtree->instance_name) == name)
        {
          reply << BT::ExportBlackboardToJSON(*subtree->blackboard).dump();
        }
      }
    }
    else if(command == "transitions")
    {
      for(const Row& row : recorder.rows)
      {
        reply << row.uid << ':' << row.status << ' ';
      }
    }
    else if(command == "log")
    {
      std::getline(words >> std::ws, log_path);
      log = std::make_unique<BT::FileLogger2>(tree, log_path);
      log_start = recorder.rows.size();
      reply << "ok";
    }
    else if(command == "endlog")
    {
      wait_for_log(log_path, xml.size(), recorder.rows.size() - log_start);
      log.reset();
      reply << "ok";
    }
    else if(command == "restart")
    {
      publisher.reset();
      publisher = publish(tree, port);
      reply << "ok";
    }
    else
    {
      throw std::runtime_error("unknown command: " + line);
    }
    std::cout << reply.str() << std::endl;
  }
}

}  // namespace

int main()
{
  try
  {
    serve();
  }
  catch(const std::exception& e)
  {
    std::cerr << "monitor_harness: " << e.what() << '\n';
    return 1;
  }
  return 0;
}
