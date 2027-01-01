; An empty scenario followed by the scenario of inventory-program.ll.
; Only the second case accepts --inventory and --limit.

@empty = private constant %program zeroinitializer
@cases = private constant [2 x ptr] [ptr @empty, ptr @program]

define i32 @main(i32 %argc, ptr %argv) {
entry:
  call void @rcl_abi_1()
  %status = call i32 @rcl_run_case(i32 %argc, ptr %argv, ptr @cases, i64 2, ptr @rcl_library_hosts)
  ret i32 %status
}
