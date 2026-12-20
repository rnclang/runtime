; Test program with no scenario. With no arguments run an empty suite,
; with one run only the first test, and with more run all three.
%v = type { i64, i64 }
%pos = type { ptr, i64, i64, i64 }
%test = type { i64, ptr, i64, ptr }

@file = private constant [8 x i8] c"main.rcl"
@lib = private constant [7 x i8] c"lib.rcl"
@same = private constant [4 x i8] c"same"
@overflow = private constant [8 x i8] c"overflow"
@different = private constant [9 x i8] c"different"

@positions = private constant [4 x %pos] [
  %pos { ptr @file, i64 8, i64 4, i64 1 },
  %pos { ptr @file, i64 8, i64 8, i64 1 },
  %pos { ptr @lib, i64 7, i64 2, i64 19 },
  %pos { ptr @file, i64 8, i64 12, i64 1 }
]

@tests = private constant [3 x %test] [
  %test { i64 0, ptr @same, i64 4, ptr @pass },
  %test { i64 1, ptr @overflow, i64 8, ptr @error },
  %test { i64 3, ptr @different, i64 9, ptr @mismatch }
]

define i32 @main(i32 %argc, ptr %argv) {
entry:
  call void @rcl_abi_1()
  %empty = icmp eq i32 %argc, 1
  br i1 %empty, label %none, label %some
none:
  %zero = call i32 @rcl_run_tests(ptr null, i64 0, ptr null, i64 0)
  ret i32 %zero
some:
  %first = icmp eq i32 %argc, 2
  %count = select i1 %first, i64 1, i64 3
  %code = call i32 @rcl_run_tests(ptr @positions, i64 4, ptr @tests, i64 %count)
  ret i32 %code
}

define internal i32 @pass(ptr %ctx, ptr %frame, ptr %out) {
entry:
  %v0 = alloca %v
  store %v zeroinitializer, ptr %v0
  call void @rcl_v_str(ptr @same, i64 4, ptr %v0)
  call void @rcl_eq(ptr %v0, ptr %v0, ptr %out)
  call void @rcl_v_drop(ptr %v0)
  ret i32 0
}

define internal i32 @error(ptr %ctx, ptr %frame, ptr %out) {
entry:
  %a = alloca %v
  %b = alloca %v
  store %v zeroinitializer, ptr %a
  store %v zeroinitializer, ptr %b
  call void @rcl_v_int(i64 9223372036854775807, ptr %a)
  call void @rcl_v_int(i64 1, ptr %b)
  %status = call i32 @rcl_int_add(ptr %ctx, i32 2, ptr %a, ptr %b, ptr %out)
  call void @rcl_v_drop(ptr %a)
  call void @rcl_v_drop(ptr %b)
  ret i32 %status
}

define internal i32 @mismatch(ptr %ctx, ptr %frame, ptr %out) {
entry:
  %a = alloca %v
  %b = alloca %v
  store %v zeroinitializer, ptr %a
  store %v zeroinitializer, ptr %b
  call void @rcl_v_str(ptr @same, i64 4, ptr %a)
  call void @rcl_v_str(ptr @different, i64 9, ptr %b)
  call void @rcl_eq(ptr %a, ptr %b, ptr %out)
  call void @rcl_v_drop(ptr %a)
  call void @rcl_v_drop(ptr %b)
  ret i32 0
}
