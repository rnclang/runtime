; Test program with no scenario. With no arguments run an empty suite,
; with one run the passing tests, and with more run all five.
%v = type { i64, i64 }
%pos = type { ptr, i64, i64, i64 }
%test = type { i64, ptr, i64, ptr }

@file = private constant [8 x i8] c"main.rcl"
@lib = private constant [7 x i8] c"lib.rcl"
@same = private constant [4 x i8] c"same"
@overflow = private constant [8 x i8] c"overflow"
@invalid = private constant [7 x i8] c"invalid"
@different = private constant [9 x i8] c"different"

@positions = private constant [6 x %pos] [
  %pos { ptr @file, i64 8, i64 4, i64 1 },
  %pos { ptr @file, i64 8, i64 8, i64 1 },
  %pos { ptr @lib, i64 7, i64 2, i64 19 },
  %pos { ptr @file, i64 8, i64 12, i64 1 },
  %pos { ptr @file, i64 8, i64 16, i64 1 },
  %pos { ptr @file, i64 8, i64 14, i64 13 }
]

@insert_name = private constant [6 x i8] c"insert"
@tests = private constant [5 x %test] [
  %test { i64 0, ptr @same, i64 4, ptr @pass },
  %test { i64 0, ptr @insert_name, i64 6, ptr @insert },
  %test { i64 1, ptr @overflow, i64 8, ptr @error },
  %test { i64 3, ptr @invalid, i64 7, ptr @parse_error },
  %test { i64 4, ptr @different, i64 9, ptr @mismatch }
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
  %count = select i1 %first, i64 2, i64 5
  %code = call i32 @rcl_run_tests(ptr @positions, i64 6, ptr @tests, i64 %count)
  ret i32 %code
}

; template twice returns int:
;     param text: string = trim(resources.digits)
;     values:
;         count: parse[int](text) * len(resources.raw)
;     data: count
@int = private constant { i64, ptr, ptr, ptr } { i64 3, ptr null, ptr null, ptr null }
@digits = private constant [5 x i8] c" 21\0D\0A"
@raw = private constant [2 x i8] c"\00\FF"
@bindings = private constant [2 x { i64, ptr }] [
  { i64, ptr } { i64 0, ptr @default_text },
  { i64, ptr } { i64 1, ptr @double_text }
]
@template = private constant { i64, i64, ptr, i64, ptr } {
  i64 1, i64 2, ptr @bindings, i64 2, ptr @body
}

define internal i32 @default_text(ptr %ctx, ptr %frame, ptr %out) {
entry:
  %arg = alloca %v
  store %v zeroinitializer, ptr %arg
  call void @rcl_v_str(ptr @digits, i64 5, ptr %arg)
  %status = call i32 @rcl_fn_trim(ptr %ctx, i32 2, ptr null, ptr %arg, i64 1, ptr %out)
  call void @rcl_v_drop(ptr %arg)
  ret i32 %status
}

define internal i32 @double_text(ptr %ctx, ptr %frame, ptr %out) {
entry:
  %n = alloca %v
  %two = alloca %v
  %bytes = alloca %v
  store %v zeroinitializer, ptr %bytes
  store %v zeroinitializer, ptr %n
  store %v zeroinitializer, ptr %two
  %text = call ptr @rcl_frame_get(ptr %frame, i64 0, i64 0)
  %status = call i32 @rcl_fn_parse(ptr %ctx, i32 2, ptr @int, ptr %text, i64 1, ptr %n)
  %ok = icmp eq i32 %status, 0
  br i1 %ok, label %length, label %done
length:
  call void @rcl_v_bytes(ptr @raw, i64 2, ptr %bytes)
  %size = call i32 @rcl_fn_len(ptr %ctx, i32 2, ptr null, ptr %bytes, i64 1, ptr %two)
  %valid = icmp eq i32 %size, 0
  br i1 %valid, label %multiply, label %done
multiply:
  %product = call i32 @rcl_int_mul(ptr %ctx, i32 2, ptr %n, ptr %two, ptr %out)
  br label %done
done:
  %result = phi i32 [ %status, %entry ], [ %size, %length ], [ %product, %multiply ]
  call void @rcl_v_drop(ptr %bytes)
  call void @rcl_v_drop(ptr %n)
  call void @rcl_v_drop(ptr %two)
  ret i32 %result
}

define internal i32 @body(ptr %ctx, ptr %frame, ptr %out) {
entry:
  %v0 = call ptr @rcl_frame_get(ptr %frame, i64 0, i64 1)
  call void @rcl_v_copy(ptr %v0, ptr %out)
  ret i32 0
}

define internal i32 @pass(ptr %ctx, ptr %frame, ptr %out) {
entry:
  %arg = alloca %v
  %got = alloca %v
  %want = alloca %v
  store %v zeroinitializer, ptr %arg
  store %v zeroinitializer, ptr %got
  store %v zeroinitializer, ptr %want
  %status = call i32 @rcl_render(ptr %ctx, i32 -1, ptr @template, ptr %arg, ptr %got)
  %ok = icmp eq i32 %status, 0
  br i1 %ok, label %compare, label %done
compare:
  call void @rcl_v_int(i64 42, ptr %want)
  call void @rcl_eq(ptr %got, ptr %want, ptr %out)
  br label %done
done:
  call void @rcl_v_drop(ptr %arg)
  call void @rcl_v_drop(ptr %got)
  call void @rcl_v_drop(ptr %want)
  ret i32 %status
}

define internal i32 @parse_error(ptr %ctx, ptr %frame, ptr %out) {
entry:
  %arg = alloca %v
  store %v zeroinitializer, ptr %arg
  call void @rcl_v_str(ptr @same, i64 4, ptr %arg)
  %status = call i32 @rcl_render(ptr %ctx, i32 5, ptr @template, ptr %arg, ptr %out)
  call void @rcl_v_drop(ptr %arg)
  ret i32 %status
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

; A section without each gives one element. Insert it with a margin.
@spaces = private constant [2 x i8] c"  "
@wanted = private constant [7 x i8] c"  same\0A"
@fragment = private constant {i64, ptr, i64, i64, i64} {
  i64 0, ptr @spaces, i64 2, i64 1, i64 0
}

define internal i32 @chosen(ptr %ctx, ptr %frame, ptr %out) {
entry:
  call void @rcl_v_str(ptr @same, i64 4, ptr %out)
  ret i32 0
}

; Match the second pattern inside a collection callback.
@arms = private constant [2 x ptr] [ptr @mismatch, ptr @chosen]

define internal i32 @line(ptr %ctx, ptr %frame, ptr %out) {
entry:
  %patterns = alloca [2 x %v]
  %second = getelementptr inbounds %v, ptr %patterns, i64 1
  %subject = alloca %v
  store [2 x %v] zeroinitializer, ptr %patterns
  store %v zeroinitializer, ptr %subject
  call void @rcl_v_int(i64 1, ptr %patterns)
  call void @rcl_v_int(i64 -1, ptr %second)
  call void @rcl_v_int(i64 -1, ptr %subject)
  %status = call i32 @rcl_match(ptr %ctx, i32 0, ptr %frame, ptr %subject,
    ptr null, i64 0, ptr %patterns, ptr @arms, i64 2, ptr @mismatch, ptr %out)
  call void @rcl_v_drop(ptr %subject)
  call void @rcl_v_drop(ptr %second)
  call void @rcl_v_drop(ptr %patterns)
  ret i32 %status
}

define internal i32 @insert(ptr %ctx, ptr %frame, ptr %out) {
entry:
  %list = alloca %v
  %actual = alloca %v
  %expected = alloca %v
  store %v zeroinitializer, ptr %list
  store %v zeroinitializer, ptr %actual
  store %v zeroinitializer, ptr %expected
  %status = call i32 @rcl_collect(ptr %ctx, i32 0, ptr %frame, ptr null,
    ptr null, ptr null, ptr @line, ptr %list)
  %ok = icmp eq i32 %status, 0
  br i1 %ok, label %compare, label %done
compare:
  call void @rcl_block_build(ptr %list, i64 1, ptr @fragment, i64 1, ptr %actual)
  call void @rcl_v_str(ptr @wanted, i64 7, ptr %expected)
  call void @rcl_eq(ptr %actual, ptr %expected, ptr %out)
  br label %done
done:
  call void @rcl_v_drop(ptr %list)
  call void @rcl_v_drop(ptr %actual)
  call void @rcl_v_drop(ptr %expected)
  ret i32 %status
}
