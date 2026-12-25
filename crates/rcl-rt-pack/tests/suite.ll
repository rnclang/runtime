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
@bindings = private constant [2 x { i64, ptr, ptr, i64 }] [
  { i64, ptr, ptr, i64 } { i64 0, ptr @default_text, ptr null, i64 0 },
  { i64, ptr, ptr, i64 } { i64 1, ptr @double_text, ptr null, i64 0 }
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

; Exercise the exported operator signatures with the same slots as a compiled
; expression. A failed check makes the passing template test fail.
define internal i1 @operators(ptr %ctx) {
entry:
  %seven = alloca %v
  store %v zeroinitializer, ptr %seven
  %two = alloca %v
  store %v zeroinitializer, ptr %two
  %zero = alloca %v
  store %v zeroinitializer, ptr %zero
  %tmp = alloca %v
  store %v zeroinitializer, ptr %tmp
  %expected = alloca %v
  store %v zeroinitializer, ptr %expected
  %flag = alloca %v
  store %v zeroinitializer, ptr %flag
  %list = alloca %v
  store %v zeroinitializer, ptr %list
  %map = alloca %v
  store %v zeroinitializer, ptr %map
  %key = alloca %v
  store %v zeroinitializer, ptr %key
  call void @rcl_v_int(i64 7, ptr %seven)
  call void @rcl_v_int(i64 2, ptr %two)
  call void @rcl_v_int(i64 0, ptr %zero)
  call void @rcl_v_str(ptr @same, i64 4, ptr %key)
  call void @rcl_list_new(ptr %seven, i64 1, ptr %list)
  %made = call i32 @rcl_map_new(ptr %ctx, ptr null, ptr null, i64 0, ptr %map)
  %ready = icmp eq i32 %made, 0
  br i1 %ready, label %test, label %drop
test:
  %int_sub.code = call i32 @rcl_int_sub(ptr %ctx, i32 2, ptr %seven, ptr %two, ptr %tmp)
  %int_sub.ok = icmp eq i32 %int_sub.code, 0
  call void @rcl_v_int(i64 5, ptr %expected)
  call void @rcl_eq(ptr %tmp, ptr %expected, ptr %flag)
  %int_sub.truth = call i32 @rcl_v_truth(ptr %flag)
  %int_sub.matches = icmp eq i32 %int_sub.truth, 1
  %int_sub.valid = and i1 %int_sub.ok, %int_sub.matches
  %int_div.code = call i32 @rcl_int_div(ptr %ctx, i32 2, ptr %seven, ptr %two, ptr %tmp)
  %int_div.ok = icmp eq i32 %int_div.code, 0
  call void @rcl_v_int(i64 3, ptr %expected)
  call void @rcl_eq(ptr %tmp, ptr %expected, ptr %flag)
  %int_div.truth = call i32 @rcl_v_truth(ptr %flag)
  %int_div.matches = icmp eq i32 %int_div.truth, 1
  %int_div.valid = and i1 %int_div.ok, %int_div.matches
  %int_div.through = and i1 %int_sub.valid, %int_div.valid
  %int_rem.code = call i32 @rcl_int_rem(ptr %ctx, i32 2, ptr %seven, ptr %two, ptr %tmp)
  %int_rem.ok = icmp eq i32 %int_rem.code, 0
  call void @rcl_v_int(i64 1, ptr %expected)
  call void @rcl_eq(ptr %tmp, ptr %expected, ptr %flag)
  %int_rem.truth = call i32 @rcl_v_truth(ptr %flag)
  %int_rem.matches = icmp eq i32 %int_rem.truth, 1
  %int_rem.valid = and i1 %int_rem.ok, %int_rem.matches
  %int_rem.through = and i1 %int_div.through, %int_rem.valid
  %int_neg.code = call i32 @rcl_int_neg(ptr %ctx, i32 2, ptr %seven, ptr %tmp)
  %int_neg.ok = icmp eq i32 %int_neg.code, 0
  call void @rcl_v_int(i64 -7, ptr %expected)
  call void @rcl_eq(ptr %tmp, ptr %expected, ptr %flag)
  %int_neg.truth = call i32 @rcl_v_truth(ptr %flag)
  %int_neg.matches = icmp eq i32 %int_neg.truth, 1
  %int_neg.valid = and i1 %int_neg.ok, %int_neg.matches
  %int_neg.through = and i1 %int_rem.through, %int_neg.valid
  %list_index.code = call i32 @rcl_list_index(ptr %ctx, i32 2, ptr %list, ptr %zero, ptr %tmp)
  %list_index.ok = icmp eq i32 %list_index.code, 0
  call void @rcl_v_int(i64 7, ptr %expected)
  call void @rcl_eq(ptr %tmp, ptr %expected, ptr %flag)
  %list_index.truth = call i32 @rcl_v_truth(ptr %flag)
  %list_index.matches = icmp eq i32 %list_index.truth, 1
  %list_index.valid = and i1 %list_index.ok, %list_index.matches
  %list_index.through = and i1 %int_neg.through, %list_index.valid
  call void @rcl_lt(ptr %two, ptr %seven, ptr %flag)
  %lt.truth = call i32 @rcl_v_truth(ptr %flag)
  %lt.matches = icmp eq i32 %lt.truth, 1
  %any_index.code = call i32 @rcl_any_index(ptr %ctx, i32 2, ptr %list, ptr %zero, ptr %tmp)
  %any_index.ok = icmp eq i32 %any_index.code, 0
  call void @rcl_eq(ptr %tmp, ptr %seven, ptr %flag)
  %any_index.truth = call i32 @rcl_v_truth(ptr %flag)
  %any_index.matches = icmp eq i32 %any_index.truth, 1
  %any_index.valid = and i1 %any_index.ok, %any_index.matches
  %any_index.through = and i1 %list_index.through, %any_index.valid
  %lt.through = and i1 %any_index.through, %lt.matches
  call void @rcl_le(ptr %seven, ptr %seven, ptr %flag)
  %le.truth = call i32 @rcl_v_truth(ptr %flag)
  %le.matches = icmp eq i32 %le.truth, 1
  %le.through = and i1 %lt.through, %le.matches
  call void @rcl_gt(ptr %seven, ptr %two, ptr %flag)
  %gt.truth = call i32 @rcl_v_truth(ptr %flag)
  %gt.matches = icmp eq i32 %gt.truth, 1
  %gt.through = and i1 %le.through, %gt.matches
  call void @rcl_ge(ptr %two, ptr %two, ptr %flag)
  %ge.truth = call i32 @rcl_v_truth(ptr %flag)
  %ge.matches = icmp eq i32 %ge.truth, 1
  %ge.through = and i1 %gt.through, %ge.matches
  call void @rcl_in_list(ptr %seven, ptr %list, ptr %flag)
  %in_list.truth = call i32 @rcl_v_truth(ptr %flag)
  %in_list.matches = icmp eq i32 %in_list.truth, 1
  %in_list.through = and i1 %ge.through, %in_list.matches
  call void @rcl_in_map(ptr %key, ptr %map, ptr %flag)
  %in_map.truth = call i32 @rcl_v_truth(ptr %flag)
  %in_map.matches = icmp eq i32 %in_map.truth, 0
  %in_map.through = and i1 %in_list.through, %in_map.matches
  call void @rcl_map_index(ptr %map, ptr %key, ptr %tmp)
  call void @rcl_is_missing(ptr %tmp, ptr %flag)
  %is_missing.truth = call i32 @rcl_v_truth(ptr %flag)
  %is_missing.matches = icmp eq i32 %is_missing.truth, 1
  %is_missing.through = and i1 %in_map.through, %is_missing.matches
  call void @rcl_v_null(ptr %tmp)
  call void @rcl_is_null(ptr %tmp, ptr %flag)
  %is_null.truth = call i32 @rcl_v_truth(ptr %flag)
  %is_null.matches = icmp eq i32 %is_null.truth, 1
  %any_field.code = call i32 @rcl_any_field(ptr %ctx, i32 2, ptr %map, ptr %key, ptr %tmp)
  %any_field.ok = icmp eq i32 %any_field.code, 0
  call void @rcl_is_missing(ptr %tmp, ptr %flag)
  %any_field.truth = call i32 @rcl_v_truth(ptr %flag)
  %any_field.matches = icmp eq i32 %any_field.truth, 1
  %any_field.valid = and i1 %any_field.ok, %any_field.matches
  %any_field.through = and i1 %is_missing.through, %any_field.valid
  %is_null.through = and i1 %any_field.through, %is_null.matches
  call void @rcl_is_type(ptr %seven, ptr @int, ptr %flag)
  %is_int.truth = call i32 @rcl_v_truth(ptr %flag)
  %is_int.matches = icmp eq i32 %is_int.truth, 1
  %is_int.through = and i1 %is_null.through, %is_int.matches
  call void @rcl_narrow(ptr %seven, ptr @int, ptr %tmp)
  call void @rcl_eq(ptr %seven, ptr %tmp, ptr %flag)
  %narrow.truth = call i32 @rcl_v_truth(ptr %flag)
  %narrow.matches = icmp eq i32 %narrow.truth, 1
  %narrow.through = and i1 %is_int.through, %narrow.matches
  %one_line.code = call i32 @rcl_one_line(ptr %ctx, i32 2, ptr %key, ptr %tmp)
  %one_line.ok = icmp eq i32 %one_line.code, 0
  call void @rcl_eq(ptr %key, ptr %tmp, ptr %flag)
  %one_line.truth = call i32 @rcl_v_truth(ptr %flag)
  %one_line.matches = icmp eq i32 %one_line.truth, 1
  %one_line.valid = and i1 %one_line.ok, %one_line.matches
  %one_line.through = and i1 %narrow.through, %one_line.valid
  br label %drop
drop:
  %passed = phi i1 [ false, %entry ], [ %one_line.through, %test ]
  call void @rcl_v_drop(ptr %seven)
  call void @rcl_v_drop(ptr %two)
  call void @rcl_v_drop(ptr %zero)
  call void @rcl_v_drop(ptr %tmp)
  call void @rcl_v_drop(ptr %expected)
  call void @rcl_v_drop(ptr %flag)
  call void @rcl_v_drop(ptr %list)
  call void @rcl_v_drop(ptr %map)
  call void @rcl_v_drop(ptr %key)
  ret i1 %passed
}

@document = private constant [7 x i8] c"{\22x\22:7}"
@pointer = private constant [2 x i8] c"/x"

; Probe a dotted name, a typed target, a variadic call, a camel-case
; symbol and a zero-argument call from the same argument array.
define internal i1 @functions(ptr %ctx) {
entry:
  %args = alloca [2 x %v]
  store [2 x %v] zeroinitializer, ptr %args
  %second = getelementptr %v, ptr %args, i64 1
  %result = alloca %v
  store %v zeroinitializer, ptr %result
  %expected = alloca %v
  store %v zeroinitializer, ptr %expected
  %flag = alloca %v
  store %v zeroinitializer, ptr %flag
  call void @rcl_v_str(ptr @document, i64 7, ptr %args)
  call void @rcl_v_str(ptr @pointer, i64 2, ptr %second)
  %decoded = call i32 @rcl_fn_json_decode(ptr %ctx, i32 2, ptr @int, ptr %args, i64 2, ptr %result)
  %decoded.ok = icmp eq i32 %decoded, 0
  call void @rcl_v_int(i64 7, ptr %expected)
  call void @rcl_eq(ptr %result, ptr %expected, ptr %flag)
  %seven = call i32 @rcl_v_truth(ptr %flag)
  %is.seven = icmp eq i32 %seven, 1
  %first = and i1 %decoded.ok, %is.seven
  call void @rcl_v_copy(ptr %result, ptr %args)
  call void @rcl_v_int(i64 3, ptr %second)
  %largest = call i32 @rcl_fn_max(ptr %ctx, i32 2, ptr null, ptr %args, i64 2, ptr %result)
  %largest.ok = icmp eq i32 %largest, 0
  call void @rcl_eq(ptr %result, ptr %expected, ptr %flag)
  %maximum = call i32 @rcl_v_truth(ptr %flag)
  %is.max = icmp eq i32 %maximum, 1
  %next = and i1 %largest.ok, %is.max
  %empty = call i32 @rcl_map_new(ptr %ctx, ptr null, ptr null, i64 0, ptr %args)
  %empty.ok = icmp eq i32 %empty, 0
  %length = call i32 @rcl_fn_len(ptr %ctx, i32 2, ptr null, ptr %args, i64 1, ptr %result)
  %length.ok = icmp eq i32 %length, 0
  call void @rcl_v_int(i64 0, ptr %expected)
  call void @rcl_eq(ptr %result, ptr %expected, ptr %flag)
  %zero = call i32 @rcl_v_truth(ptr %flag)
  %is.zero = icmp eq i32 %zero, 1
  %map = and i1 %empty.ok, %length.ok
  %last = and i1 %map, %is.zero
  %both = and i1 %first, %next
  %ok = and i1 %both, %last
  call void @rcl_v_drop(ptr %args)
  call void @rcl_v_drop(ptr %second)
  call void @rcl_v_drop(ptr %result)
  call void @rcl_v_drop(ptr %expected)
  call void @rcl_v_drop(ptr %flag)
  ret i1 %ok
}

@numeric.instant = private constant [20 x i8] c"2000-01-01T00:00:00Z"
@numeric.datetime = private constant { i64, ptr, ptr, ptr } { i64 6, ptr null, ptr null, ptr null }

@instant.min = private constant [20 x i8] c"0001-01-01T00:00:00Z"
@instant.before = private constant [30 x i8] c"1969-12-31T23:59:59.999999999Z"
@instant.max = private constant [30 x i8] c"9999-12-31T23:59:59.999999999Z"

; Invalid inputs preserve a live list. A valid instant replaces it.
define internal i1 @literal_date(ptr %ctx, ptr %text, i64 %len, i64 %seconds, i32 %nanos) {
entry:
  %arg = alloca %v
  %live = alloca %v
  %expected = alloca %v
  %flag = alloca %v
  store %v zeroinitializer, ptr %arg
  store %v zeroinitializer, ptr %live
  store %v zeroinitializer, ptr %expected
  store %v zeroinitializer, ptr %flag
  call void @rcl_v_str(ptr %text, i64 %len, ptr %arg)
  call void @rcl_list_new(ptr %arg, i64 1, ptr %live)
  call void @rcl_list_new(ptr %arg, i64 1, ptr %expected)
  call void @rcl_v_datetime(i64 -62135596801, i32 0, ptr %live)
  call void @rcl_v_datetime(i64 253402300800, i32 0, ptr %live)
  call void @rcl_v_datetime(i64 0, i32 1000000000, ptr %live)
  call void @rcl_v_datetime(i64 0, i32 -1, ptr %live)
  call void @rcl_eq(ptr %live, ptr %expected, ptr %flag)
  %kept = call i32 @rcl_v_truth(ptr %flag)
  %unchanged = icmp eq i32 %kept, 1
  call void @rcl_v_datetime(i64 %seconds, i32 %nanos, ptr %live)
  %status = call i32 @rcl_fn_parse(ptr %ctx, i32 2, ptr @numeric.datetime, ptr %arg, i64 1, ptr %expected)
  %parsed = icmp eq i32 %status, 0
  call void @rcl_eq(ptr %live, ptr %expected, ptr %flag)
  %same = call i32 @rcl_v_truth(ptr %flag)
  %matches = icmp eq i32 %same, 1
  %valid = and i1 %parsed, %matches
  %ok = and i1 %unchanged, %valid
  call void @rcl_v_drop(ptr %arg)
  call void @rcl_v_drop(ptr %live)
  call void @rcl_v_drop(ptr %expected)
  call void @rcl_v_drop(ptr %flag)
  ret i1 %ok
}

; Check scalar results in the same initialized slots used by generated code.
define internal i1 @numbers(ptr %ctx) {
entry:
  %a = alloca %v
  store %v zeroinitializer, ptr %a
  %b = alloca %v
  store %v zeroinitializer, ptr %b
  %n = alloca %v
  store %v zeroinitializer, ptr %n
  %tmp = alloca %v
  store %v zeroinitializer, ptr %tmp
  %expected = alloca %v
  store %v zeroinitializer, ptr %expected
  %flag = alloca %v
  store %v zeroinitializer, ptr %flag
  %stamp = alloca %v
  store %v zeroinitializer, ptr %stamp
  %shifted = alloca %v
  store %v zeroinitializer, ptr %shifted
  call void @rcl_v_float(i64 4618441417868443648, ptr %a) ; 6.0
  call void @rcl_v_float(i64 4611686018427387904, ptr %b) ; 2.0
  call void @rcl_v_int(i64 2, ptr %n)
  %float_add.status = call i32 @rcl_float_add(ptr %ctx, i32 2, ptr %a, ptr %b, ptr %tmp)
  %float_add.ok = icmp eq i32 %float_add.status, 0
  call void @rcl_v_float(i64 4620693217682128896, ptr %expected) ; 8.0
  call void @rcl_eq(ptr %tmp, ptr %expected, ptr %flag)
  %float_add.truth = call i32 @rcl_v_truth(ptr %flag)
  %float_add.matches = icmp eq i32 %float_add.truth, 1
  %float_add.valid = and i1 %float_add.ok, %float_add.matches
  %float_add.through = and i1 true, %float_add.valid
  %float_sub.status = call i32 @rcl_float_sub(ptr %ctx, i32 2, ptr %a, ptr %b, ptr %tmp)
  %float_sub.ok = icmp eq i32 %float_sub.status, 0
  call void @rcl_v_float(i64 4616189618054758400, ptr %expected) ; 4.0
  call void @rcl_eq(ptr %tmp, ptr %expected, ptr %flag)
  %float_sub.truth = call i32 @rcl_v_truth(ptr %flag)
  %float_sub.matches = icmp eq i32 %float_sub.truth, 1
  %float_sub.valid = and i1 %float_sub.ok, %float_sub.matches
  %float_sub.through = and i1 %float_add.through, %float_sub.valid
  %float_mul.status = call i32 @rcl_float_mul(ptr %ctx, i32 2, ptr %a, ptr %b, ptr %tmp)
  %float_mul.ok = icmp eq i32 %float_mul.status, 0
  call void @rcl_v_float(i64 4622945017495814144, ptr %expected) ; 12.0
  call void @rcl_eq(ptr %tmp, ptr %expected, ptr %flag)
  %float_mul.truth = call i32 @rcl_v_truth(ptr %flag)
  %float_mul.matches = icmp eq i32 %float_mul.truth, 1
  %float_mul.valid = and i1 %float_mul.ok, %float_mul.matches
  %float_mul.through = and i1 %float_sub.through, %float_mul.valid
  %float_div.status = call i32 @rcl_float_div(ptr %ctx, i32 2, ptr %a, ptr %b, ptr %tmp)
  %float_div.ok = icmp eq i32 %float_div.status, 0
  call void @rcl_v_float(i64 4613937818241073152, ptr %expected) ; 3.0
  call void @rcl_eq(ptr %tmp, ptr %expected, ptr %flag)
  %float_div.truth = call i32 @rcl_v_truth(ptr %flag)
  %float_div.matches = icmp eq i32 %float_div.truth, 1
  %float_div.valid = and i1 %float_div.ok, %float_div.matches
  %float_div.through = and i1 %float_mul.through, %float_div.valid
  call void @rcl_float_neg(ptr %a, ptr %tmp)
  call void @rcl_v_float(i64 -4604930618986332160, ptr %expected) ; -6.0
  call void @rcl_eq(ptr %tmp, ptr %expected, ptr %flag)
  %float_neg.truth = call i32 @rcl_v_truth(ptr %flag)
  %float_neg.matches = icmp eq i32 %float_neg.truth, 1
  %float_neg.valid = and i1 true, %float_neg.matches
  %float_neg.through = and i1 %float_div.through, %float_neg.valid
  call void @rcl_v_duration(i64 7, ptr %a)
  call void @rcl_v_duration(i64 2, ptr %b)
  %duration_add.status = call i32 @rcl_duration_add(ptr %ctx, i32 2, ptr %a, ptr %b, ptr %tmp)
  %duration_add.ok = icmp eq i32 %duration_add.status, 0
  call void @rcl_v_duration(i64 9, ptr %expected)
  call void @rcl_eq(ptr %tmp, ptr %expected, ptr %flag)
  %duration_add.truth = call i32 @rcl_v_truth(ptr %flag)
  %duration_add.matches = icmp eq i32 %duration_add.truth, 1
  %duration_add.valid = and i1 %duration_add.ok, %duration_add.matches
  %duration_add.through = and i1 %float_neg.through, %duration_add.valid
  %duration_sub.status = call i32 @rcl_duration_sub(ptr %ctx, i32 2, ptr %a, ptr %b, ptr %tmp)
  %duration_sub.ok = icmp eq i32 %duration_sub.status, 0
  call void @rcl_v_duration(i64 5, ptr %expected)
  call void @rcl_eq(ptr %tmp, ptr %expected, ptr %flag)
  %duration_sub.truth = call i32 @rcl_v_truth(ptr %flag)
  %duration_sub.matches = icmp eq i32 %duration_sub.truth, 1
  %duration_sub.valid = and i1 %duration_sub.ok, %duration_sub.matches
  %duration_sub.through = and i1 %duration_add.through, %duration_sub.valid
  %duration_mul.status = call i32 @rcl_duration_mul(ptr %ctx, i32 2, ptr %a, ptr %n, ptr %tmp)
  %duration_mul.ok = icmp eq i32 %duration_mul.status, 0
  call void @rcl_v_duration(i64 14, ptr %expected)
  call void @rcl_eq(ptr %tmp, ptr %expected, ptr %flag)
  %duration_mul.truth = call i32 @rcl_v_truth(ptr %flag)
  %duration_mul.matches = icmp eq i32 %duration_mul.truth, 1
  %duration_mul.valid = and i1 %duration_mul.ok, %duration_mul.matches
  %duration_mul.through = and i1 %duration_sub.through, %duration_mul.valid
  %duration_div.status = call i32 @rcl_duration_div(ptr %ctx, i32 2, ptr %a, ptr %n, ptr %tmp)
  %duration_div.ok = icmp eq i32 %duration_div.status, 0
  call void @rcl_v_duration(i64 3, ptr %expected)
  call void @rcl_eq(ptr %tmp, ptr %expected, ptr %flag)
  %duration_div.truth = call i32 @rcl_v_truth(ptr %flag)
  %duration_div.matches = icmp eq i32 %duration_div.truth, 1
  %duration_div.valid = and i1 %duration_div.ok, %duration_div.matches
  %duration_div.through = and i1 %duration_mul.through, %duration_div.valid
  %duration_ratio.status = call i32 @rcl_duration_ratio(ptr %ctx, i32 2, ptr %a, ptr %b, ptr %tmp)
  %duration_ratio.ok = icmp eq i32 %duration_ratio.status, 0
  call void @rcl_v_int(i64 3, ptr %expected)
  call void @rcl_eq(ptr %tmp, ptr %expected, ptr %flag)
  %duration_ratio.truth = call i32 @rcl_v_truth(ptr %flag)
  %duration_ratio.matches = icmp eq i32 %duration_ratio.truth, 1
  %duration_ratio.valid = and i1 %duration_ratio.ok, %duration_ratio.matches
  %duration_ratio.through = and i1 %duration_div.through, %duration_ratio.valid
  %duration_neg.status = call i32 @rcl_duration_neg(ptr %ctx, i32 2, ptr %a, ptr %tmp)
  %duration_neg.ok = icmp eq i32 %duration_neg.status, 0
  call void @rcl_v_duration(i64 -7, ptr %expected)
  call void @rcl_eq(ptr %tmp, ptr %expected, ptr %flag)
  %duration_neg.truth = call i32 @rcl_v_truth(ptr %flag)
  %duration_neg.matches = icmp eq i32 %duration_neg.truth, 1
  %duration_neg.valid = and i1 %duration_neg.ok, %duration_neg.matches
  %duration_neg.through = and i1 %duration_ratio.through, %duration_neg.valid
  call void @rcl_v_str(ptr @numeric.instant, i64 20, ptr %b)
  %parse.status = call i32 @rcl_fn_parse(ptr %ctx, i32 2, ptr @numeric.datetime, ptr %b, i64 1, ptr %stamp)
  %parsed = icmp eq i32 %parse.status, 0
  br i1 %parsed, label %shift, label %drop
shift:
  %add = call i32 @rcl_datetime_add(ptr %ctx, i32 2, ptr %stamp, ptr %a, ptr %shifted)
  %added = icmp eq i32 %add, 0
  br i1 %added, label %verify, label %drop
verify:
  %sub = call i32 @rcl_datetime_sub(ptr %ctx, i32 2, ptr %shifted, ptr %a, ptr %tmp)
  %sub.ok = icmp eq i32 %sub, 0
  call void @rcl_eq(ptr %tmp, ptr %stamp, ptr %flag)
  %same = call i32 @rcl_v_truth(ptr %flag)
  %restored = icmp eq i32 %same, 1
  %sub.valid = and i1 %sub.ok, %restored
  %diff = call i32 @rcl_datetime_diff(ptr %ctx, i32 2, ptr %shifted, ptr %stamp, ptr %tmp)
  %diff.ok = icmp eq i32 %diff, 0
  call void @rcl_eq(ptr %tmp, ptr %a, ptr %flag)
  %seven = call i32 @rcl_v_truth(ptr %flag)
  %correct = icmp eq i32 %seven, 1
  %diff.valid = and i1 %diff.ok, %correct
  ; The parsed instant plus seven nanoseconds must match a literal.
  call void @rcl_v_datetime(i64 946684800, i32 7, ptr %expected)
  call void @rcl_eq(ptr %shifted, ptr %expected, ptr %flag)
  %instant.truth = call i32 @rcl_v_truth(ptr %flag)
  %instant.valid = icmp eq i32 %instant.truth, 1
  %datetime.ops = and i1 %sub.valid, %diff.valid
  %datetime.valid = and i1 %datetime.ops, %instant.valid
  %first = call i1 @literal_date(ptr %ctx, ptr @instant.min, i64 20, i64 -62135596800, i32 0)
  %before = call i1 @literal_date(ptr %ctx, ptr @instant.before, i64 30, i64 -1, i32 999999999)
  %last = call i1 @literal_date(ptr %ctx, ptr @instant.max, i64 30, i64 253402300799, i32 999999999)
  %ends = and i1 %first, %last
  %dates = and i1 %ends, %before
  %numeric = and i1 %duration_neg.through, %datetime.valid
  %all = and i1 %numeric, %dates
  br label %drop
drop:
  %passed = phi i1 [ false, %entry ], [ false, %shift ], [ %all, %verify ]
  call void @rcl_v_drop(ptr %a)
  call void @rcl_v_drop(ptr %b)
  call void @rcl_v_drop(ptr %n)
  call void @rcl_v_drop(ptr %tmp)
  call void @rcl_v_drop(ptr %expected)
  call void @rcl_v_drop(ptr %flag)
  call void @rcl_v_drop(ptr %stamp)
  call void @rcl_v_drop(ptr %shifted)
  ret i1 %passed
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
  %ops = call i1 @operators(ptr %ctx)
  %numbers.ok = call i1 @numbers(ptr %ctx)
  %arith = and i1 %ops, %numbers.ok
  %functions.ok = call i1 @functions(ptr %ctx)
  %checks = and i1 %arith, %functions.ok
  br i1 %checks, label %equal, label %failed
failed:
  call void @rcl_v_bool(i32 0, ptr %out)
  br label %done
equal:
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
